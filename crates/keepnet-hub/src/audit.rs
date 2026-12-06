//! The audit log: who did what to what, and how it went.

use crate::db::Db;
use crate::util::now_ms;
use keepnet_proto::api::AuditEntry;
use rusqlite::{Connection, params};

/// Inserts one audit row on an existing connection (use inside transactions).
pub fn insert(
    conn: &Connection,
    actor: &str,
    action: &str,
    target: &str,
    result: &str,
    detail: &str,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO audit_log(at, actor, action, target, result, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![now_ms(), actor, action, target, result, detail],
    )?;
    Ok(())
}

/// Best-effort audit entry: a failure to log is itself logged, never fatal.
pub async fn record(db: &Db, actor: &str, action: &str, target: &str, result: &str, detail: &str) {
    let (actor, action, target, result, detail) = (
        actor.to_string(),
        action.to_string(),
        target.to_string(),
        result.to_string(),
        detail.to_string(),
    );
    if let Err(e) = db
        .call(move |c| insert(c, &actor, &action, &target, &result, &detail))
        .await
    {
        tracing::error!("could not write audit entry: {e}");
    }
}

/// Newest first; `before` is an exclusive id cursor.
pub fn list(
    conn: &Connection,
    limit: u32,
    before: Option<i64>,
) -> rusqlite::Result<Vec<AuditEntry>> {
    let mut stmt = conn.prepare(
        "SELECT id, at, actor, action, target, result, detail FROM audit_log \
         WHERE (?1 IS NULL OR id < ?1) ORDER BY id DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![before, limit], |r| {
        Ok(AuditEntry {
            id: r.get(0)?,
            at_ms: r.get(1)?,
            actor: r.get(2)?,
            action: r.get(3)?,
            target: r.get(4)?,
            result: r.get(5)?,
            detail: r.get(6)?,
        })
    })?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn insert_and_page() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("k.db")).unwrap();
        for i in 0..5 {
            record(&db, "owner", "test.action", &format!("t{i}"), "ok", "").await;
        }
        let all = db.call(|c| list(c, 100, None)).await.unwrap();
        assert_eq!(all.len(), 5);
        assert_eq!(all[0].target, "t4", "newest first");
        let cursor = all[2].id;
        let older = db.call(move |c| list(c, 100, Some(cursor))).await.unwrap();
        assert_eq!(older.len(), 2);
        assert!(older.iter().all(|e| e.id < cursor));
        let one = db.call(|c| list(c, 1, None)).await.unwrap();
        assert_eq!(one.len(), 1);
    }
}
