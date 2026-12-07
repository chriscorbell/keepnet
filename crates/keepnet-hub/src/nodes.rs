//! Data access for the `nodes` table.

use crate::audit;
use crate::db::Db;
use crate::error::ApiErr;
use crate::util::{now_ms, random_token, sha256_hex};
use keepnet_proto::api::NodeSummary;
use keepnet_proto::{ErrorBody, ErrorCode, Place, Volume, path};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

/// Join tokens live one hour by default and work once.
pub const JOIN_TOKEN_TTL_MS: i64 = 3600 * 1000;
/// Every join token starts with this.
pub const JOIN_TOKEN_PREFIX: &str = "kjt_";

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
    pub home_path: Option<String>,
    pub start_path: Option<String>,
    pub places_json: String,
}

const COLS: &str = "id, name, os, arch, hostname, agent_version, enrolled_at, last_seen_at, revoked_at, volumes_json, home_path, start_path, places_json";

/// Most places stored per node; the rest of an agent's list is dropped.
pub const MAX_PLACES: usize = 64;
/// Longest place name (in characters) kept.
pub const MAX_PLACE_NAME_CHARS: usize = 100;
/// Longest path (in bytes) kept for a home, start or place path.
pub const MAX_PLACE_PATH_BYTES: usize = 4096;

/// What an agent's hello says about where to start, checked for storing:
/// paths normalized, bad ones dropped (a bad `home_path` or `start_path`
/// becomes none, a bad place is left out), names trimmed and cut to
/// [`MAX_PLACE_NAME_CHARS`], at most [`MAX_PLACES`] places.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoredPlaces {
    pub home_path: Option<String>,
    pub start_path: Option<String>,
    pub places: Vec<Place>,
}

fn clean_path(raw: &str) -> Option<String> {
    if raw.len() > MAX_PLACE_PATH_BYTES {
        return None;
    }
    path::normalize(raw).ok()
}

impl StoredPlaces {
    /// What the hello says, checked for storing.
    pub fn from_hello(h: &keepnet_proto::agent::Hello) -> StoredPlaces {
        StoredPlaces::clean(h.home_path.as_deref(), h.start_path.as_deref(), &h.places)
    }

    /// Checks the places fields of a hello or of an `AgentEvent::Places`.
    pub fn clean(
        home_path: Option<&str>,
        start_path: Option<&str>,
        raw_places: &[Place],
    ) -> StoredPlaces {
        let mut places: Vec<Place> = Vec::new();
        for p in raw_places {
            if places.len() >= MAX_PLACES {
                break;
            }
            let name: String = p
                .name
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(MAX_PLACE_NAME_CHARS)
                .collect();
            let (Some(path), false) = (clean_path(&p.path), name.is_empty()) else {
                continue;
            };
            places.push(Place {
                name,
                path,
                kind: p.kind,
            });
        }
        StoredPlaces {
            home_path: home_path.and_then(clean_path),
            start_path: start_path.and_then(clean_path),
            places,
        }
    }

    /// The `places_json` column's text.
    pub fn places_json(&self) -> String {
        serde_json::to_string(&self.places).unwrap_or_else(|_| "[]".into())
    }
}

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
            home_path: r.get(10)?,
            start_path: r.get(11)?,
            places_json: r.get(12)?,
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
            // Filled from the live connection by the caller (see `http::nodes`).
            writable: false,
            read_only_paths: Vec::new(),
            transfers: false,
            home_path: self.home_path.clone(),
            start_path: self.start_path.clone(),
            places: serde_json::from_str::<Vec<Place>>(&self.places_json).unwrap_or_default(),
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

/// Stores the places an agent reported after its hello (`AgentEvent::Places`):
/// the home and start paths and the sidebar shortcuts, replacing what was
/// there. Touches no other column, and matches nothing for a revoked node.
/// Returns whether a row was updated.
pub fn set_places(conn: &Connection, id: &str, places: &StoredPlaces) -> rusqlite::Result<bool> {
    let n = conn.execute(
        "UPDATE nodes SET home_path = ?2, start_path = ?3, places_json = ?4 \
         WHERE id = ?1 AND revoked_at IS NULL",
        params![
            id,
            places.home_path,
            places.start_path,
            places.places_json()
        ],
    )?;
    Ok(n > 0)
}

pub fn touch_last_seen(conn: &Connection, id: &str, now: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE nodes SET last_seen_at = ?2 WHERE id = ?1",
        rusqlite::params![id, now],
    )?;
    Ok(())
}

/// Deletes join tokens that expired or were used more than a day ago.
pub fn purge_join_tokens(conn: &Connection, now: i64) -> rusqlite::Result<usize> {
    let cutoff = now - 24 * 3600 * 1000;
    conn.execute(
        "DELETE FROM join_tokens WHERE expires_at < ?1 OR (used_at IS NOT NULL AND used_at < ?1)",
        [cutoff],
    )
}

/// A join token that was just created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewJoinToken {
    /// The token itself. Only its hash is stored, so this is the one chance to read it.
    pub token: String,
    /// When it stops working (Unix ms).
    pub expires_at_ms: i64,
    /// The node the token enrolls or re-enrolls (the audit target): the
    /// requested name, the re-enrolled node's name, or empty when the name
    /// comes from the machine's hostname.
    pub target: String,
}

/// Creates a join token that works once and expires after `ttl_ms`.
///
/// `node_name` (checked like any node name, and not already taken) pins the
/// name of the node it enrolls; `reenroll_node_id` makes it replace the
/// credential of that existing node. Give at most one. Writes an audit row
/// for `actor` (`owner` from the web UI, `cli` from the command line) in the
/// same transaction.
pub async fn create_join_token(
    db: &Db,
    node_name: Option<&str>,
    reenroll_node_id: Option<&str>,
    ttl_ms: i64,
    actor: &str,
) -> Result<NewJoinToken, ApiErr> {
    let name = node_name.map(str::trim).filter(|n| !n.is_empty());
    if let Some(n) = name {
        path::validate_node_name(n).map_err(|e| ApiErr::invalid(e.to_string()))?;
    }
    if name.is_some() && reenroll_node_id.is_some() {
        return Err(ApiErr::invalid(
            "give either node_name or reenroll_node_id, not both",
        ));
    }
    let (name, re) = (
        name.map(str::to_string),
        reenroll_node_id.map(str::to_string),
    );
    let actor = actor.to_string();
    let token = format!("{JOIN_TOKEN_PREFIX}{}", random_token(32));
    let hash = sha256_hex(&token);
    let now = now_ms();
    let expires = now + ttl_ms;
    let outcome: Result<String, ErrorBody> = db
        .call(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let target = if let Some(id) = &re {
                match by_id(&tx, id)? {
                    Some(n) => n.name,
                    None => {
                        return Ok(Err(ErrorBody::new(
                            ErrorCode::NodeNotFound,
                            "no such node to re-enroll",
                        )));
                    }
                }
            } else if let Some(n) = &name {
                if by_name(&tx, n)?.is_some() {
                    return Ok(Err(ErrorBody::new(
                        ErrorCode::Conflict,
                        format!("a node named {n} already exists"),
                    )));
                }
                n.clone()
            } else {
                String::new()
            };
            tx.execute(
                "INSERT INTO join_tokens(token_hash, created_at, expires_at, node_name, reenroll_node_id) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![hash, now, expires, name, re],
            )?;
            audit::insert(
                &tx,
                &actor,
                if re.is_some() { "node.reenroll_token" } else { "node.join_token" },
                &target,
                "ok",
                "",
            )?;
            tx.commit()?;
            Ok(Ok(target))
        })
        .await?;
    Ok(NewJoinToken {
        token,
        expires_at_ms: expires,
        target: outcome?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    fn place(name: &str, path: &str, kind: keepnet_proto::PlaceKind) -> Place {
        Place {
            name: name.into(),
            path: path.into(),
            kind,
        }
    }

    #[test]
    fn clean_normalizes_and_drops_bad_places() {
        use keepnet_proto::PlaceKind;
        let raw = [
            place(" Docs ", "/home/alice//Documents/", PlaceKind::Documents),
            place("", "/srv/data", PlaceKind::Custom),
            place("Relative", "srv/data", PlaceKind::Custom),
            place("Bell\u{7}\n", "/srv/media", PlaceKind::Custom),
        ];
        let p = StoredPlaces::clean(Some("/home/alice/"), Some("not/absolute"), &raw);
        assert_eq!(p.home_path.as_deref(), Some("/home/alice"));
        assert_eq!(p.start_path, None);
        assert_eq!(
            p.places,
            [
                place("Docs", "/home/alice/Documents", PlaceKind::Documents),
                place("Bell", "/srv/media", PlaceKind::Custom),
            ]
        );
        let many: Vec<Place> = (0..MAX_PLACES + 5)
            .map(|i| place(&format!("p{i}"), &format!("/p{i}"), PlaceKind::Custom))
            .collect();
        assert_eq!(
            StoredPlaces::clean(None, None, &many).places.len(),
            MAX_PLACES
        );
    }

    #[tokio::test]
    async fn set_places_replaces_only_the_places_columns() {
        use keepnet_proto::PlaceKind;
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("k.db")).unwrap();
        db.call(|c| {
            c.execute(
                "INSERT INTO nodes(id, name, credential_hash, os, arch, hostname, agent_version, enrolled_at, \
                 volumes_json, home_path, start_path, places_json) \
                 VALUES ('n1', 'node-a', 'h', 'linux', 'x86_64', 'host', '1', 1, '[]', '/old', '/old', '[]')",
                [],
            )
        })
        .await
        .unwrap();
        let before = db.call(|c| by_id(c, "n1")).await.unwrap().unwrap();
        let stored = StoredPlaces::clean(
            Some("/home/alice"),
            None,
            &[place("Home", "/home/alice", PlaceKind::Home)],
        );
        let s = stored.clone();
        assert!(db.call(move |c| set_places(c, "n1", &s)).await.unwrap());
        let after = db.call(|c| by_id(c, "n1")).await.unwrap().unwrap();
        assert_eq!(after.home_path.as_deref(), Some("/home/alice"));
        assert_eq!(after.start_path, None, "an absent field clears the old one");
        assert_eq!(after.places_json, stored.places_json());
        let summary = after.summary(true, 0);
        assert_eq!(summary.places, stored.places);
        // Nothing else moved.
        assert_eq!(
            (
                &after.os,
                &after.arch,
                &after.hostname,
                &after.agent_version
            ),
            (
                &before.os,
                &before.arch,
                &before.hostname,
                &before.agent_version
            )
        );
        assert_eq!(after.volumes_json, before.volumes_json);
        assert_eq!(after.last_seen_at, before.last_seen_at);
        assert_eq!(after.enrolled_at, before.enrolled_at);

        // An unknown or revoked node matches nothing.
        let s = stored.clone();
        assert!(!db.call(move |c| set_places(c, "nope", &s)).await.unwrap());
        db.call(|c| c.execute("UPDATE nodes SET revoked_at = 5", []))
            .await
            .unwrap();
        let empty = StoredPlaces::default();
        assert!(!db.call(move |c| set_places(c, "n1", &empty)).await.unwrap());
        let still = db.call(|c| by_id(c, "n1")).await.unwrap().unwrap();
        assert_eq!(still.home_path.as_deref(), Some("/home/alice"));
    }

    async fn audit_rows(db: &Db) -> Vec<(String, String, String)> {
        db.call(|c| audit::list(c, 50, None))
            .await
            .unwrap()
            .into_iter()
            .map(|e| (e.actor, e.action, e.target))
            .collect()
    }

    #[tokio::test]
    async fn creates_tokens_with_validation_and_audit() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("k.db")).unwrap();
        let t = create_join_token(&db, Some(" node-a "), None, 90_000, "cli")
            .await
            .unwrap();
        assert!(t.token.starts_with(JOIN_TOKEN_PREFIX));
        assert_eq!(t.target, "node-a");
        assert!((now_ms() + 80_000..=now_ms() + 90_000).contains(&t.expires_at_ms));
        let stored: (String, i64, Option<String>) = db
            .call(|c| {
                c.query_row(
                    "SELECT token_hash, expires_at, node_name FROM join_tokens",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
            })
            .await
            .unwrap();
        assert_eq!(stored.0, sha256_hex(&t.token));
        assert_eq!(stored.1, t.expires_at_ms);
        assert_eq!(stored.2.as_deref(), Some("node-a"));

        // Validation: bad name, both options, unknown node.
        let code = |r: Result<NewJoinToken, ApiErr>| r.unwrap_err().code();
        assert_eq!(
            code(create_join_token(&db, Some("Bad Name"), None, 1000, "cli").await),
            ErrorCode::InvalidRequest
        );
        assert_eq!(
            code(create_join_token(&db, Some("a"), Some("b"), 1000, "cli").await),
            ErrorCode::InvalidRequest
        );
        assert_eq!(
            code(create_join_token(&db, None, Some("nope"), 1000, "cli").await),
            ErrorCode::NodeNotFound
        );
        // A blank name means no name; the name of an existing node is taken.
        let t = create_join_token(&db, Some("  "), None, 1000, "owner")
            .await
            .unwrap();
        assert_eq!(t.target, "");
        db.call(|c| {
            c.execute(
                "INSERT INTO nodes(id, name, credential_hash, os, arch, hostname, agent_version, enrolled_at) \
                 VALUES ('n1', 'node-b', 'h', 'linux', 'x86_64', 'host', '1', 1)",
                [],
            )
        })
        .await
        .unwrap();
        assert_eq!(
            code(create_join_token(&db, Some("node-b"), None, 1000, "cli").await),
            ErrorCode::Conflict
        );
        let t = create_join_token(&db, None, Some("n1"), 1000, "cli")
            .await
            .unwrap();
        assert_eq!(t.target, "node-b");

        assert_eq!(
            audit_rows(&db).await,
            [
                ("cli".into(), "node.reenroll_token".into(), "node-b".into()),
                ("owner".into(), "node.join_token".into(), "".into()),
                ("cli".into(), "node.join_token".into(), "node-a".into()),
            ],
            "failed requests leave no token and no audit row"
        );
        let n: i64 = db
            .call(|c| c.query_row("SELECT COUNT(*) FROM join_tokens", [], |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(n, 3);
    }

    #[tokio::test]
    async fn old_join_tokens_are_purged() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("k.db")).unwrap();
        let day = 24 * 3600 * 1000i64;
        let now = 100 * day;
        let left: Vec<String> = db
            .call(move |c| {
                // (hash, expires_at, used_at)
                let rows = [
                    ("live", now + 1000, None),
                    ("just-expired", now - 1000, None),
                    ("old-expired", now - 2 * day, None),
                    ("old-used", now + 1000, Some(now - 2 * day)),
                    ("recently-used", now + 1000, Some(now - 1000)),
                ];
                for (hash, exp, used) in rows {
                    c.execute(
                        "INSERT INTO join_tokens(token_hash, created_at, expires_at, used_at) VALUES (?1, 0, ?2, ?3)",
                        rusqlite::params![hash, exp, used],
                    )?;
                }
                assert_eq!(purge_join_tokens(c, now)?, 2);
                let mut stmt = c.prepare("SELECT token_hash FROM join_tokens ORDER BY token_hash")?;
                stmt.query_map([], |r| r.get(0))?.collect()
            })
            .await
            .unwrap();
        assert_eq!(left, ["just-expired", "live", "recently-used"]);
    }
}
