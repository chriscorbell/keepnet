//! Data access for the `nodes` table.

use keepnet_proto::Volume;
use keepnet_proto::api::NodeSummary;
use rusqlite::{Connection, OptionalExtension, Row};

#[derive(Debug, Clone)]
pub struct NodeRow {
    pub id: String,
    pub name: String,
    pub os: String,
    pub arch: String,
    pub hostname: String,
    pub agent_version: String,
    pub enrolled_at: i64,
    pub last_seen_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub volumes_json: String,
}

const COLS: &str = "id, name, os, arch, hostname, agent_version, enrolled_at, last_seen_at, revoked_at, volumes_json";

impl NodeRow {
    fn from_row(r: &Row<'_>) -> rusqlite::Result<NodeRow> {
        Ok(NodeRow {
            id: r.get(0)?,
            name: r.get(1)?,
            os: r.get(2)?,
            arch: r.get(3)?,
            hostname: r.get(4)?,
            agent_version: r.get(5)?,
            enrolled_at: r.get(6)?,
            last_seen_at: r.get(7)?,
            revoked_at: r.get(8)?,
            volumes_json: r.get(9)?,
        })
    }

    pub fn summary(&self, online: bool, now_ms: i64) -> NodeSummary {
        NodeSummary {
            id: self.id.clone(),
            name: self.name.clone(),
            online,
            last_seen_ms: if online {
                Some(now_ms)
            } else {
                self.last_seen_at
            },
            os: self.os.clone(),
            arch: self.arch.clone(),
            hostname: self.hostname.clone(),
            agent_version: self.agent_version.clone(),
            enrolled_at_ms: self.enrolled_at,
            revoked: self.revoked_at.is_some(),
            volumes: serde_json::from_str::<Vec<Volume>>(&self.volumes_json).unwrap_or_default(),
        }
    }
}

pub fn by_name(conn: &Connection, name: &str) -> rusqlite::Result<Option<NodeRow>> {
    conn.query_row(
        &format!("SELECT {COLS} FROM nodes WHERE name = ?1"),
        [name],
        NodeRow::from_row,
    )
    .optional()
}

pub fn by_id(conn: &Connection, id: &str) -> rusqlite::Result<Option<NodeRow>> {
    conn.query_row(
        &format!("SELECT {COLS} FROM nodes WHERE id = ?1"),
        [id],
        NodeRow::from_row,
    )
    .optional()
}

pub fn all(conn: &Connection) -> rusqlite::Result<Vec<NodeRow>> {
    let mut stmt = conn.prepare(&format!("SELECT {COLS} FROM nodes ORDER BY name"))?;
    let rows = stmt.query_map([], NodeRow::from_row)?;
    rows.collect()
}

/// Stores the volumes an agent reported.
pub fn set_volumes(conn: &Connection, id: &str, volumes: &[Volume]) -> rusqlite::Result<()> {
    let json = serde_json::to_string(volumes).unwrap_or_else(|_| "[]".into());
    conn.execute(
        "UPDATE nodes SET volumes_json = ?2 WHERE id = ?1",
        rusqlite::params![id, json],
    )?;
    Ok(())
}

pub fn touch_last_seen(conn: &Connection, id: &str, now: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE nodes SET last_seen_at = ?2 WHERE id = ?1",
        rusqlite::params![id, now],
    )?;
    Ok(())
}
