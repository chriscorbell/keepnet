//! Starred folders and files (the API keeps the name "pins") and recent files.

use super::extract::{ApiJson, ApiQuery};
use super::nodes::resolve_node;
use crate::error::{ApiErr, ApiResult};
use crate::state::Shared;
use crate::util::now_ms;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get};
use axum::{Json, Router};
use keepnet_proto::api::{
    CreatePinRequest, MAX_RECENT, Pin, PinList, RecentAction, RecentItem, RecentList,
    RecordRecentRequest,
};
use keepnet_proto::fs::{EntryKind, FileCategory};
use keepnet_proto::{ErrorCode, path, routes};
use rusqlite::{Connection, params};
use serde::Deserialize;

pub fn routes() -> Router<Shared> {
    Router::new()
        .route(routes::PINS, get(list_pins).post(create_pin))
        .route(routes::PIN, delete(delete_pin))
        .route(
            routes::RECENT,
            get(list_recent).post(record_recent).delete(clear_recent),
        )
}

const DEFAULT_RECENT: u32 = 50;

fn pin_name(node: &str, path: &str) -> String {
    match path::file_name(path) {
        "" => node.to_string(),
        n => n.to_string(),
    }
}

fn pin_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Pin> {
    let node: String = r.get(1)?;
    let path: String = r.get(2)?;
    let kind = if r.get::<_, String>(4)? == "file" {
        EntryKind::File
    } else {
        EntryKind::Dir
    };
    let name = pin_name(&node, &path);
    Ok(Pin {
        id: r.get(0)?,
        kind,
        category: FileCategory::from_name(&name, kind),
        name,
        node,
        path,
        created_at_ms: r.get(3)?,
    })
}

const PIN_SELECT: &str = "SELECT p.id, n.name, p.path, p.created_at, p.kind FROM pins p JOIN nodes n ON n.id = p.node_id";

async fn list_pins(State(state): State<Shared>) -> ApiResult<Json<PinList>> {
    let pins = state
        .db
        .call(|c| {
            let mut stmt = c.prepare(&format!("{PIN_SELECT} ORDER BY p.id"))?;
            stmt.query_map([], pin_from_row)?.collect()
        })
        .await?;
    Ok(Json(PinList { pins }))
}

async fn create_pin(
    State(state): State<Shared>,
    ApiJson(req): ApiJson<CreatePinRequest>,
) -> ApiResult<Json<Pin>> {
    let kind = match req.kind {
        None | Some(EntryKind::Dir) => "dir",
        Some(EntryKind::File) => "file",
        Some(_) => return Err(ApiErr::invalid("a starred item is a folder or a file")),
    };
    let node = resolve_node(&state, &req.node).await?;
    let wire = path::normalize(&req.path).map_err(|e| ApiErr::invalid(e.to_string()))?;
    if kind == "file" && wire == "/" {
        return Err(ApiErr::invalid("a starred file needs a file path"));
    }
    let now = now_ms();
    // Starring what is already starred returns the existing star, whichever
    // kind it was starred as.
    let pin = state
        .db
        .call(move |c| {
            c.execute(
                "INSERT OR IGNORE INTO pins(node_id, path, created_at, kind) VALUES (?1, ?2, ?3, ?4)",
                params![node.id, wire, now, kind],
            )?;
            c.query_row(
                &format!("{PIN_SELECT} WHERE p.node_id = ?1 AND p.path = ?2"),
                params![node.id, wire],
                pin_from_row,
            )
        })
        .await?;
    Ok(Json(pin))
}

async fn delete_pin(State(state): State<Shared>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    let id: i64 = id
        .parse()
        .map_err(|_| ApiErr::invalid("pin ids are numbers"))?;
    let removed = state
        .db
        .call(move |c| c.execute("DELETE FROM pins WHERE id = ?1", [id]))
        .await?;
    if removed == 0 {
        return Err(ApiErr::new(ErrorCode::NotFound, "no such pin"));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct RecentQuery {
    limit: Option<u32>,
}

fn action_str(action: RecentAction) -> &'static str {
    match action {
        RecentAction::Opened => "opened",
        RecentAction::Previewed => "previewed",
        RecentAction::Downloaded => "downloaded",
    }
}

fn parse_action(s: &str) -> RecentAction {
    match s {
        "previewed" => RecentAction::Previewed,
        "downloaded" => RecentAction::Downloaded,
        _ => RecentAction::Opened,
    }
}

async fn list_recent(
    State(state): State<Shared>,
    ApiQuery(q): ApiQuery<RecentQuery>,
) -> ApiResult<Json<RecentList>> {
    let limit = q
        .limit
        .unwrap_or(DEFAULT_RECENT)
        .clamp(1, MAX_RECENT as u32);
    let items = state
        .db
        .call(move |c| {
            let mut stmt = c.prepare(
                "SELECT n.name, r.path, r.name, r.action, r.at FROM recent r \
                 JOIN nodes n ON n.id = r.node_id ORDER BY r.at DESC, r.rowid DESC LIMIT ?1",
            )?;
            stmt.query_map([limit], |r| {
                let name: String = r.get(2)?;
                let action: String = r.get(3)?;
                Ok(RecentItem {
                    node: r.get(0)?,
                    path: r.get(1)?,
                    category: FileCategory::from_name(&name, EntryKind::File),
                    name,
                    action: parse_action(&action),
                    at_ms: r.get(4)?,
                })
            })?
            .collect()
        })
        .await?;
    Ok(Json(RecentList { items }))
}

async fn record_recent(
    State(state): State<Shared>,
    ApiJson(req): ApiJson<RecordRecentRequest>,
) -> ApiResult<StatusCode> {
    let node = resolve_node(&state, &req.node).await?;
    let wire = path::normalize(&req.path).map_err(|e| ApiErr::invalid(e.to_string()))?;
    if wire == "/" {
        return Err(ApiErr::invalid("a recent file needs a file path"));
    }
    let name = path::file_name(&wire).to_string();
    let action = action_str(req.action);
    let now = now_ms();
    state
        .db
        .call(move |c| {
            c.execute(
                "INSERT INTO recent(node_id, path, name, action, at) VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT(node_id, path) DO UPDATE SET \
                 name = excluded.name, action = excluded.action, at = excluded.at",
                params![node.id, wire, name, action, now],
            )?;
            c.execute(
                "DELETE FROM recent WHERE rowid NOT IN \
                 (SELECT rowid FROM recent ORDER BY at DESC, rowid DESC LIMIT ?1)",
                [MAX_RECENT as i64],
            )
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn clear_recent(State(state): State<Shared>) -> ApiResult<StatusCode> {
    state
        .db
        .call(|c| c.execute("DELETE FROM recent", []))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

// --- Keeping pins and recent rows consistent with file changes --------------

/// SQL condition: `path` is `?1` or below it.
const AT_OR_BELOW: &str = "(path = ?2 OR substr(path, 1, length(?2) + 1) = ?2 || '/')";

/// After a rename or move: rows at `old` or below it follow to `new`.
pub fn rewrite_paths(c: &Connection, node_id: &str, old: &str, new: &str) -> rusqlite::Result<()> {
    if old == new {
        return Ok(());
    }
    // Pins: paths only. A pin already at the new path makes the old one redundant.
    c.execute(
        &format!(
            "UPDATE OR REPLACE pins SET path = ?3 || substr(path, length(?2) + 1) \
             WHERE node_id = ?1 AND {AT_OR_BELOW}"
        ),
        params![node_id, old, new],
    )?;
    // Recent files: the item itself also takes its new name.
    c.execute(
        &format!(
            "UPDATE OR REPLACE recent SET path = ?3 || substr(path, length(?2) + 1), \
             name = CASE WHEN path = ?2 THEN ?4 ELSE name END \
             WHERE node_id = ?1 AND {AT_OR_BELOW}"
        ),
        params![node_id, old, new, path::file_name(new)],
    )?;
    Ok(())
}

/// After a trash or delete: rows at `old` or below it go away.
pub fn drop_paths(c: &Connection, node_id: &str, old: &str) -> rusqlite::Result<()> {
    for table in ["pins", "recent"] {
        c.execute(
            &format!("DELETE FROM {table} WHERE node_id = ?1 AND {AT_OR_BELOW}"),
            params![node_id, old],
        )?;
    }
    Ok(())
}
