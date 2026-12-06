//! Index settings, stored in the main database: the hub-wide ignore list
//! (`index_settings`, key `ignore`, plus `ignore_defaults_offered`, the
//! built-in patterns the hub has already added to or shown in the list) and
//! each node's opted-in network mounts
//! plus its last reported indexer status and `supported` flag (`node_index`).
//!
//! The hub owns the settings and pushes them to agents: in
//! `IndexRequest::Start`, and with `IndexRequest::Settings` when they change
//! while an agent is connected (see [`super::sync`]).

use crate::db::{Db, DbError};
use crate::util::now_ms;
use keepnet_proto::agent::index::{AgentIndexStatus, IndexSettings, NetworkMount};
use keepnet_proto::ignore::{DEFAULT_IGNORE, MAX_PATTERNS, RC1_DEFAULT_IGNORE};
use keepnet_proto::path;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};

/// Most network mounts one node can opt in.
pub const MAX_NETWORK_MOUNTS: usize = 200;

/// `index_settings` key of the patterns the hub has already offered.
const OFFERED_KEY: &str = "ignore_defaults_offered";

pub fn default_ignore() -> Vec<String> {
    DEFAULT_IGNORE.iter().map(|s| s.to_string()).collect()
}

fn get_list(conn: &Connection, key: &str) -> rusqlite::Result<Option<Vec<String>>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM index_settings WHERE key = ?1",
            [key],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw.and_then(|v| serde_json::from_str::<Vec<String>>(&v).ok()))
}

fn put_list(conn: &Connection, key: &str, list: &[String]) -> rusqlite::Result<()> {
    let json = serde_json::to_string(list).unwrap_or_else(|_| "[]".into());
    conn.execute(
        "INSERT INTO index_settings(key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, json],
    )?;
    Ok(())
}

/// The hub-wide ignore list; the built-in defaults until someone saves one.
pub fn ignore_list(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    Ok(get_list(conn, "ignore")?.unwrap_or_else(default_ignore))
}

/// Saves the ignore list. Every current default counts as offered from now
/// on, whether the list keeps it or not: the list was edited with the
/// defaults in view (or restored from them), so [`offer_new_defaults`] only
/// adds patterns that arrive in a later release.
pub fn set_ignore_list(conn: &Connection, list: &[String]) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    put_list(&tx, "ignore", list)?;
    let mut offered = get_list(&tx, OFFERED_KEY)?.unwrap_or_default();
    let known: HashSet<String> = offered.iter().cloned().collect();
    offered.extend(default_ignore().into_iter().filter(|d| !known.contains(d)));
    put_list(&tx, OFFERED_KEY, &offered)?;
    tx.commit()
}

/// Adds default patterns that this hub's saved list hasn't been offered yet:
/// run at every start, so an upgrade brings new built-in defaults to a hub
/// that saved its list earlier without overwriting what was edited.
///
/// A hub that never saved a list needs nothing (it follows the built-in
/// defaults). For one that did, `ignore_defaults_offered` records which
/// defaults were already offered; with no record yet the hub predates it, and
/// the rc1 defaults count as offered, so one deleted on purpose stays gone.
/// Every current default that isn't offered and isn't in the list yet is
/// appended (up to [`MAX_PATTERNS`]; the rest are tried again at the next
/// start, until the owner saves the list, which counts every default as
/// offered) and then counts as offered. Returns the patterns that were added. Changes nothing when
/// there is nothing to add, so a second start is a no-op.
pub fn offer_new_defaults(conn: &mut Connection) -> rusqlite::Result<Vec<String>> {
    let tx = conn.transaction()?;
    let Some(mut list) = get_list(&tx, "ignore")? else {
        return Ok(Vec::new());
    };
    let recorded = get_list(&tx, OFFERED_KEY)?;
    let mut offered: Vec<String> = recorded
        .clone()
        .unwrap_or_else(|| RC1_DEFAULT_IGNORE.iter().map(|s| s.to_string()).collect());
    let mut known: HashSet<String> = offered.iter().cloned().collect();
    let present: HashSet<String> = list.iter().map(|p| p.trim().to_string()).collect();
    let mut added = Vec::new();
    for d in DEFAULT_IGNORE {
        if known.contains(*d) {
            continue;
        }
        if present.contains(*d) {
            // Already there (added by hand): nothing to append.
            known.insert(d.to_string());
            offered.push(d.to_string());
        } else if list.len() < MAX_PATTERNS {
            list.push(d.to_string());
            added.push(d.to_string());
            known.insert(d.to_string());
            offered.push(d.to_string());
        }
    }
    if !added.is_empty() {
        put_list(&tx, "ignore", &list)?;
    }
    if recorded.as_ref() != Some(&offered) {
        put_list(&tx, OFFERED_KEY, &offered)?;
    }
    if !added.is_empty() {
        crate::audit::insert(
            &tx,
            "system",
            "index.settings_changed",
            "ignore",
            "ok",
            &format!(
                "added {} new default pattern(s) to the ignore list after an upgrade",
                added.len()
            ),
        )?;
    }
    tx.commit()?;
    Ok(added)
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
    use keepnet_proto::ignore::validate_list;

    async fn open_db() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("k.db")).unwrap();
        (dir, db)
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// Saves `list` the way an rc1 hub did: no `ignore_defaults_offered`.
    fn save_like_rc1(conn: &Connection, list: &[String]) {
        put_list(conn, "ignore", list).unwrap();
    }

    fn audit_rows(conn: &Connection) -> Vec<(String, String, String)> {
        let mut stmt = conn
            .prepare("SELECT actor, action, target FROM audit_log ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    #[tokio::test]
    async fn a_fresh_hub_follows_the_defaults_and_writes_nothing() {
        let (_dir, db) = open_db().await;
        let (added, list, offered, audit) = db
            .call(|c| {
                let added = offer_new_defaults(c)?;
                Ok((
                    added,
                    ignore_list(c)?,
                    get_list(c, OFFERED_KEY)?,
                    audit_rows(c),
                ))
            })
            .await
            .unwrap();
        assert!(added.is_empty());
        assert_eq!(list, default_ignore());
        assert_eq!(offered, None, "nothing saved, nothing recorded");
        assert!(audit.is_empty());
    }

    #[tokio::test]
    async fn an_untouched_rc1_list_gains_every_new_default_once() {
        let (_dir, db) = open_db().await;
        let rc1 = strings(RC1_DEFAULT_IGNORE);
        let saved = rc1.clone();
        let (added, list, offered, audit) = db
            .call(move |c| {
                save_like_rc1(c, &saved);
                let added = offer_new_defaults(c)?;
                Ok((
                    added,
                    ignore_list(c)?,
                    get_list(c, OFFERED_KEY)?,
                    audit_rows(c),
                ))
            })
            .await
            .unwrap();
        assert_eq!(list, default_ignore(), "the same list as a fresh hub");
        assert_eq!(added, &default_ignore()[rc1.len()..]);
        assert_eq!(offered, Some(default_ignore()));
        assert_eq!(
            audit,
            [(
                "system".to_string(),
                "index.settings_changed".to_string(),
                "ignore".to_string()
            )]
        );
        validate_list(&list).unwrap();
    }

    #[tokio::test]
    async fn an_edited_rc1_list_keeps_its_edits() {
        let (_dir, db) = open_db().await;
        // `.venv/` deleted on purpose, one pattern of its own added in front,
        // and `/usr` typed by hand before the default existed.
        let mut saved: Vec<String> = RC1_DEFAULT_IGNORE
            .iter()
            .filter(|p| **p != ".venv/")
            .map(|s| s.to_string())
            .collect();
        saved.insert(0, "/srv/skip/".into());
        saved.push("  /usr ".into());
        let expect_prefix = saved.clone();
        let (added, list, offered) = db
            .call(move |c| {
                save_like_rc1(c, &saved);
                let added = offer_new_defaults(c)?;
                Ok((added, ignore_list(c)?, get_list(c, OFFERED_KEY)?))
            })
            .await
            .unwrap();
        assert_eq!(&list[..expect_prefix.len()], expect_prefix.as_slice());
        assert!(
            !list.contains(&".venv/".to_string()),
            "a deleted default stays deleted"
        );
        assert!(list.contains(&"/srv/skip/".to_string()));
        assert_eq!(
            list.iter().filter(|p| p.trim() == "/usr").count(),
            1,
            "a default typed by hand isn't added twice"
        );
        assert!(list.contains(&"/System".to_string()));
        assert!(list.contains(&"/*:/Windows/".to_string()));
        assert!(!added.contains(&"/usr".to_string()));
        assert!(!added.contains(&".venv/".to_string()));
        // Every current default is recorded as offered, deleted or not.
        let offered = offered.unwrap();
        for d in DEFAULT_IGNORE {
            assert!(offered.contains(&d.to_string()), "{d}");
        }
        validate_list(&list).unwrap();
    }

    #[tokio::test]
    async fn a_second_start_changes_nothing() {
        let (_dir, db) = open_db().await;
        let saved = strings(RC1_DEFAULT_IGNORE);
        let (first, second, after_first, after_second, audit) = db
            .call(move |c| {
                save_like_rc1(c, &saved);
                let first = offer_new_defaults(c)?;
                let after_first = (ignore_list(c)?, get_list(c, OFFERED_KEY)?);
                let second = offer_new_defaults(c)?;
                let after_second = (ignore_list(c)?, get_list(c, OFFERED_KEY)?);
                Ok((first, second, after_first, after_second, audit_rows(c)))
            })
            .await
            .unwrap();
        assert!(!first.is_empty());
        assert!(second.is_empty());
        assert_eq!(after_first, after_second);
        assert_eq!(audit.len(), 1, "only the first start is logged");
    }

    #[tokio::test]
    async fn a_default_removed_after_the_upgrade_stays_removed() {
        let (_dir, db) = open_db().await;
        let saved = strings(RC1_DEFAULT_IGNORE);
        let (list, again) = db
            .call(move |c| {
                save_like_rc1(c, &saved);
                offer_new_defaults(c)?;
                // The owner removes `/usr` in the UI; the next start leaves it.
                let mut list = ignore_list(c)?;
                list.retain(|p| p != "/usr");
                set_ignore_list(c, &list)?;
                let again = offer_new_defaults(c)?;
                Ok((ignore_list(c)?, again))
            })
            .await
            .unwrap();
        assert!(again.is_empty());
        assert!(!list.contains(&"/usr".to_string()));
    }

    #[tokio::test]
    async fn saving_a_list_records_the_defaults_as_offered() {
        let (_dir, db) = open_db().await;
        let (list, added, offered) = db
            .call(|c| {
                // Saved on a fresh hub: only what the owner chose is kept,
                // and no default comes back at the next start.
                set_ignore_list(c, &["*.tmp".to_string()])?;
                let added = offer_new_defaults(c)?;
                Ok((ignore_list(c)?, added, get_list(c, OFFERED_KEY)?))
            })
            .await
            .unwrap();
        assert_eq!(list, ["*.tmp"]);
        assert!(added.is_empty());
        assert_eq!(offered, Some(default_ignore()));
    }

    #[tokio::test]
    async fn a_default_unknown_to_the_record_is_added_later() {
        // A release that adds a default later: the record from an earlier
        // release lacks it, so it is appended once, others stay as edited.
        let (_dir, db) = open_db().await;
        let (added, list) = db
            .call(|c| {
                let all = default_ignore();
                let last = all.last().unwrap().clone();
                let mut offered = all.clone();
                offered.pop();
                let mut saved = all.clone();
                saved.pop();
                saved.retain(|p| p != "/usr");
                put_list(c, "ignore", &saved)?;
                put_list(c, OFFERED_KEY, &offered)?;
                let added = offer_new_defaults(c)?;
                assert_eq!(added, [last]);
                Ok((added, ignore_list(c)?))
            })
            .await
            .unwrap();
        assert_eq!(added.len(), 1);
        assert!(!list.contains(&"/usr".to_string()));
        assert_eq!(list.last(), added.last());
    }

    #[tokio::test]
    async fn a_full_list_gets_what_fits_and_the_rest_waits() {
        let (_dir, db) = open_db().await;
        let (added, list, offered) = db
            .call(|c| {
                let mut saved = strings(RC1_DEFAULT_IGNORE);
                while saved.len() < MAX_PATTERNS - 3 {
                    saved.push(format!("own-{}/", saved.len()));
                }
                save_like_rc1(c, &saved);
                let added = offer_new_defaults(c)?;
                let list = ignore_list(c)?;
                let offered = get_list(c, OFFERED_KEY)?.unwrap();
                // Room appears: the next start adds the rest.
                let mut smaller = list.clone();
                smaller.retain(|p| !p.starts_with("own-"));
                put_list(c, "ignore", &smaller)?;
                let later = offer_new_defaults(c)?;
                assert!(!later.is_empty());
                assert_eq!(ignore_list(c)?.len(), smaller.len() + later.len());
                Ok((added, list, offered))
            })
            .await
            .unwrap();
        assert_eq!(added.len(), 3);
        assert_eq!(list.len(), MAX_PATTERNS);
        assert!(offered.len() < RC1_DEFAULT_IGNORE.len() + DEFAULT_IGNORE.len());
        assert!(!offered.contains(&DEFAULT_IGNORE.last().unwrap().to_string()));
    }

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
