//! The audit log: who did what to what, and how it went.

use crate::db::Db;
use crate::util::now_ms;
use keepnet_proto::api::{AuditEntry, AuditQuery};
use rusqlite::types::Value;
use rusqlite::{Connection, params, params_from_iter};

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

/// Newest first, with the optional filters of [`AuditQuery`] (all combined
/// with AND). `limit` is clamped to 1..=500 (default 100). Text matches use
/// `substr` and `instr` rather than `LIKE`, so `%` and `_` in a filter are
/// ordinary characters; the `q` match is case-insensitive for ASCII letters.
/// `result` is `ok` or `error` (anything else matches nothing).
pub fn list_filtered(conn: &Connection, q: &AuditQuery) -> rusqlite::Result<Vec<AuditEntry>> {
    let mut clauses: Vec<&str> = Vec::new();
    let mut args: Vec<Value> = Vec::new();
    if let Some(before) = q.before {
        clauses.push("id < ?");
        args.push(Value::Integer(before));
    }
    if let Some(action) = q.action.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
        if action.ends_with('.') {
            clauses.push("substr(action, 1, ?) = ?");
            args.push(Value::Integer(action.chars().count() as i64));
        } else {
            clauses.push("action = ?");
        }
        args.push(Value::Text(action.to_string()));
    }
    if let Some(node) = q.node.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        let prefix = format!("{node}:");
        clauses.push("substr(target, 1, ?) = ?");
        args.push(Value::Integer(prefix.chars().count() as i64));
        args.push(Value::Text(prefix));
    }
    match q.result.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
        None => {}
        Some("ok") => clauses.push("result = 'ok'"),
        Some("error") => clauses.push("result != 'ok'"),
        Some(_) => clauses.push("0"),
    }
    if let Some(text) = q.q.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        clauses.push("(instr(lower(target), ?) > 0 OR instr(lower(detail), ?) > 0)");
        let needle = Value::Text(text.to_ascii_lowercase());
        args.push(needle.clone());
        args.push(needle);
    }
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {} ", clauses.join(" AND "))
    };
    args.push(Value::Integer(i64::from(limit)));
    let mut stmt = conn.prepare(&format!(
        "SELECT id, at, actor, action, target, result, detail FROM audit_log \
         {where_sql}ORDER BY id DESC LIMIT ?"
    ))?;
    let rows = stmt.query_map(params_from_iter(args), |r| {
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

    async fn seeded() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("k.db")).unwrap();
        let rows = [
            (
                "file.trash",
                "node-a:/srv/data/Report.pdf",
                "ok",
                "trash entry 1",
            ),
            ("file.mkdir", "node-a:/srv/data/new", "ok", ""),
            (
                "file.rename",
                "node-b:/x/50%_done.txt",
                "ok",
                "to node-b:/x/y.txt",
            ),
            (
                "file.delete",
                "node-a:/srv/data/z",
                "permission_denied",
                "denied by the OS",
            ),
            ("trash.empty", "node-a", "ok", "3 items"),
            ("node.revoked", "node-a", "ok", ""),
            ("file.restore", "node-ab:/q", "read_only_path", ""),
        ];
        for (a, t, r, d) in rows {
            record(&db, "owner", a, t, r, d).await;
        }
        (dir, db)
    }

    async fn run(db: &Db, q: AuditQuery) -> Vec<String> {
        db.call(move |c| list_filtered(c, &q))
            .await
            .unwrap()
            .into_iter()
            .map(|e| format!("{} {}", e.action, e.target))
            .collect()
    }

    #[tokio::test]
    async fn filters() {
        let (_dir, db) = seeded().await;
        let all = run(&db, AuditQuery::default()).await;
        assert_eq!(all.len(), 7);
        assert_eq!(all[0], "file.restore node-ab:/q", "newest first");

        // Exact action, and prefix actions.
        let q = AuditQuery {
            action: Some("file.trash".into()),
            ..Default::default()
        };
        assert_eq!(
            run(&db, q).await,
            ["file.trash node-a:/srv/data/Report.pdf"]
        );
        let q = AuditQuery {
            action: Some("file.".into()),
            ..Default::default()
        };
        assert_eq!(run(&db, q).await.len(), 5);
        let q = AuditQuery {
            action: Some("file".into()),
            ..Default::default()
        };
        assert!(run(&db, q).await.is_empty(), "no prefix without the dot");

        // The node filter matches `node:` exactly, not `node-ab:` or a bare node name.
        let q = AuditQuery {
            node: Some("node-a".into()),
            ..Default::default()
        };
        let got = run(&db, q).await;
        assert_eq!(got.len(), 3, "{got:?}");
        assert!(got.iter().all(|g| g.contains("node-a:")));
        let q = AuditQuery {
            node: Some("node-%".into()),
            ..Default::default()
        };
        assert!(run(&db, q).await.is_empty(), "wildcards are literal");

        // Results.
        let q = AuditQuery {
            result: Some("error".into()),
            ..Default::default()
        };
        assert_eq!(run(&db, q).await.len(), 2);
        let q = AuditQuery {
            result: Some("ok".into()),
            ..Default::default()
        };
        assert_eq!(run(&db, q).await.len(), 5);

        // Text search: target or detail, any case, wildcards literal.
        let q = AuditQuery {
            q: Some("REPORT".into()),
            ..Default::default()
        };
        assert_eq!(
            run(&db, q).await,
            ["file.trash node-a:/srv/data/Report.pdf"]
        );
        let q = AuditQuery {
            q: Some("denied by".into()),
            ..Default::default()
        };
        assert_eq!(run(&db, q).await, ["file.delete node-a:/srv/data/z"]);
        let q = AuditQuery {
            q: Some("%".into()),
            ..Default::default()
        };
        assert_eq!(run(&db, q).await, ["file.rename node-b:/x/50%_done.txt"]);
        let q = AuditQuery {
            q: Some("_".into()),
            ..Default::default()
        };
        assert_eq!(run(&db, q).await.len(), 1);

        // Filters combine, and paging still works.
        let q = AuditQuery {
            node: Some("node-a".into()),
            action: Some("file.".into()),
            result: Some("ok".into()),
            ..Default::default()
        };
        assert_eq!(run(&db, q).await.len(), 2);
        let first = db
            .call(|c| {
                list_filtered(
                    c,
                    &AuditQuery {
                        action: Some("file.".into()),
                        limit: Some(2),
                        ..Default::default()
                    },
                )
            })
            .await
            .unwrap();
        assert_eq!(first.len(), 2);
        let cursor = first[1].id;
        let next = db
            .call(move |c| {
                list_filtered(
                    c,
                    &AuditQuery {
                        action: Some("file.".into()),
                        before: Some(cursor),
                        ..Default::default()
                    },
                )
            })
            .await
            .unwrap();
        assert_eq!(next.len(), 3);
        assert!(next.iter().all(|e| e.id < cursor));
    }

    #[tokio::test]
    async fn limit_is_clamped() {
        let (_dir, db) = seeded().await;
        let q = AuditQuery {
            limit: Some(0),
            ..Default::default()
        };
        assert_eq!(run(&db, q).await.len(), 1);
        let q = AuditQuery {
            limit: Some(100_000),
            ..Default::default()
        };
        assert_eq!(run(&db, q).await.len(), 7);
    }
}
