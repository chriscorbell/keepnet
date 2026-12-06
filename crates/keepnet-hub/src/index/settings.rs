//! Index settings, stored in the main database: the hub-wide ignore list
//! (`index_settings`, key `ignore`) and each node's opted-in network mounts
//! plus its last reported indexer status and `supported` flag (`node_index`).
//!
//! The hub owns the settings and pushes them to agents: in
//! `IndexRequest::Start`, and with `IndexRequest::Settings` when they change
//! while an agent is connected (see [`super::sync`]).

use crate::db::{Db, DbError};
use crate::util::now_ms;
use keepnet_proto::agent::index::{AgentIndexStatus, IndexSettings, NetworkMount};
use keepnet_proto::ignore::DEFAULT_IGNORE;
use keepnet_proto::path;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashMap;

/// Most network mounts one node can opt in.
pub const MAX_NETWORK_MOUNTS: usize = 200;

pub fn default_ignore() -> Vec<String> {
    DEFAULT_IGNORE.iter().map(|s| s.to_string()).collect()
}

/// The hub-wide ignore list; the built-in defaults until someone saves one.
pub fn ignore_list(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM index_settings WHERE key = 'ignore'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw
        .and_then(|v| serde_json::from_str::<Vec<String>>(&v).ok())
        .unwrap_or_else(default_ignore))
}

pub fn set_ignore_list(conn: &Connection, list: &[String]) -> rusqlite::Result<()> {
    let json = serde_json::to_string(list).unwrap_or_else(|_| "[]".into());
    conn.execute(
        "INSERT INTO index_settings(key, value) VALUES ('ignore', ?1) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [json],
    )?;
    Ok(())
}

/// A node's opted-in network mount points.
pub fn network_mounts(conn: &Connection, node_id: &str) -> rusqlite::Result<Vec<String>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT network_mounts FROM node_index WHERE node_id = ?1",
            [node_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw
        .and_then(|v| serde_json::from_str::<Vec<String>>(&v).ok())
        .unwrap_or_default())
}

/// Replaces a node's opted-in mounts. The node must exist.
pub fn set_network_mounts(
    conn: &Connection,
    node_id: &str,
    mounts: &[String],
) -> rusqlite::Result<()> {
    let json = serde_json::to_string(mounts).unwrap_or_else(|_| "[]".into());
    conn.execute(
        "INSERT INTO node_index(node_id, network_mounts) VALUES (?1, ?2) \
         ON CONFLICT(node_id) DO UPDATE SET network_mounts = excluded.network_mounts",
        params![node_id, json],
    )?;
    Ok(())
}

/// Checks and canonicalizes the mount points a client sent: absolute wire
/// paths, no duplicates, in the given order.
pub fn validate_mounts(raw: &[String]) -> Result<Vec<String>, String> {
    if raw.len() > MAX_NETWORK_MOUNTS {
        return Err(format!("at most {MAX_NETWORK_MOUNTS} network mounts"));
    }
    let mut out: Vec<String> = Vec::with_capacity(raw.len());
    for m in raw {
        let n = path::normalize(m).map_err(|e| format!("{m:?}: {e}"))?;
        if n == "/" {
            return Err("\"/\" is not a network mount".into());
        }
        if !out.contains(&n) {
            out.push(n);
        }
    }
    Ok(out)
}

/// The settings to push to a node's agent.
pub fn for_node(conn: &Connection, node_id: &str) -> rusqlite::Result<IndexSettings> {
    Ok(IndexSettings {
        ignore: ignore_list(conn)?,
        network_mounts: network_mounts(conn, node_id)?,
    })
}

pub async fn settings_for_node(db: &Db, node_id: &str) -> Result<IndexSettings, DbError> {
    let id = node_id.to_string();
    db.call(move |c| for_node(c, &id)).await
}

/// Remembers whether the node's agent advertised `index` on its last connect.
pub fn set_supported(conn: &Connection, node_id: &str, supported: bool) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO node_index(node_id, supported) VALUES (?1, ?2) \
         ON CONFLICT(node_id) DO UPDATE SET supported = excluded.supported",
        params![node_id, supported],
    )?;
    Ok(())
}

/// Stores the agent's last reported status.
pub fn set_status(
    conn: &Connection,
    node_id: &str,
    status: &AgentIndexStatus,
) -> rusqlite::Result<()> {
    let json = serde_json::to_string(status).unwrap_or_else(|_| "{}".into());
    conn.execute(
        "INSERT INTO node_index(node_id, status_json, status_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT(node_id) DO UPDATE SET status_json = excluded.status_json, status_at = excluded.status_at",
        params![node_id, json, now_ms()],
    )?;
    Ok(())
}

/// Everything stored per node in `node_index`.
#[derive(Debug, Clone, Default)]
pub struct NodeIndexRow {
    pub network_mounts: Vec<String>,
    pub status: Option<AgentIndexStatus>,
    pub supported: bool,
    pub status_at: Option<i64>,
}

/// All `node_index` rows by node id.
pub fn all_node_rows(conn: &Connection) -> rusqlite::Result<HashMap<String, NodeIndexRow>> {
    let mut stmt = conn.prepare(
        "SELECT node_id, network_mounts, status_json, supported, status_at FROM node_index",
    )?;
    let rows = stmt.query_map([], |r| {
        let id: String = r.get(0)?;
        let mounts: String = r.get(1)?;
        let status: Option<String> = r.get(2)?;
        Ok((
            id,
            NodeIndexRow {
                network_mounts: serde_json::from_str(&mounts).unwrap_or_default(),
                status: status.and_then(|s| serde_json::from_str(&s).ok()),
                supported: r.get(3)?,
                status_at: r.get(4)?,
            },
        ))
    })?;
    rows.collect()
}

/// The mounts to show for a node: the ones its agent reported (enabled when
/// opted in) plus opted-in ones the agent no longer reports.
pub fn merge_mounts(reported: &[NetworkMount], opted_in: &[String]) -> Vec<NetworkMount> {
    let mut out: Vec<NetworkMount> = reported
        .iter()
        .map(|m| NetworkMount {
            mount_point: m.mount_point.clone(),
            fs_type: m.fs_type.clone(),
            enabled: opted_in.contains(&m.mount_point),
        })
        .collect();
    for m in opted_in {
        if !out.iter().any(|o| &o.mount_point == m) {
            out.push(NetworkMount {
                mount_point: m.clone(),
                fs_type: String::new(),
                enabled: true,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mounts_are_validated_and_deduplicated() {
        assert_eq!(
            validate_mounts(&["/mnt/share".into(), "/mnt//share/".into(), "/C:/x".into()]).unwrap(),
            ["/mnt/share", "/C:/x"]
        );
        assert!(validate_mounts(&["mnt/share".into()]).is_err());
        assert!(validate_mounts(&["/a/../b".into()]).is_err());
        assert!(validate_mounts(&["/".into()]).is_err());
        let many: Vec<String> = (0..201).map(|i| format!("/m/{i}")).collect();
        assert!(validate_mounts(&many).is_err());
    }

    #[test]
    fn merge_lists_reported_and_stale_opt_ins() {
        let reported = vec![
            NetworkMount {
                mount_point: "/mnt/a".into(),
                fs_type: "nfs4".into(),
                enabled: false,
            },
            NetworkMount {
                mount_point: "/mnt/b".into(),
                fs_type: "cifs".into(),
                enabled: true,
            },
        ];
        let merged = merge_mounts(&reported, &["/mnt/a".into(), "/mnt/gone".into()]);
        let view: Vec<_> = merged
            .iter()
            .map(|m| (m.mount_point.as_str(), m.fs_type.as_str(), m.enabled))
            .collect();
        assert_eq!(
            view,
            [
                ("/mnt/a", "nfs4", true),
                ("/mnt/b", "cifs", false),
                ("/mnt/gone", "", true)
            ]
        );
    }
}
