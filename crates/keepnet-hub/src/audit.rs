//! The audit log: who did what to what, and how it went.

use crate::db::Db;
use crate::util::now_ms;
use keepnet_proto::api::{AuditEntry, AuditQuery, ConflictMode};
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

const ALL_CONFLICT_MODES: [ConflictMode; 4] = [
    ConflictMode::Ask,
    ConflictMode::Replace,
    ConflictMode::KeepBoth,
    ConflictMode::Skip,
];

/// Splits and normalizes an [`AuditQuery::target`] (`node:/wire/path`) into
/// the node name and the normalized wire path.
pub fn parse_target(raw: &str) -> Result<(String, String), String> {
    let raw = raw.trim();
    let (node, path) = raw
        .split_once(':')
        .filter(|(node, path)| !node.is_empty() && path.starts_with('/'))
        .ok_or("target must look like node:/path")?;
    let path = keepnet_proto::path::normalize(path).map_err(|e| e.to_string())?;
    Ok((node.to_string(), path))
}

/// The `target` filter's clause and arguments for the location `node:path`
/// (already normalized): rows whose target is that location or inside it,
/// plus the changes that put something there: successful moves and copies
/// whose destination (`to node:/dest (conflict)` in the detail) is the
/// location or inside it, and a successful rename whose new name makes the
/// location (a rename records the new name only, so its destination is the
/// target's folder plus that name). Everything is compared with `substr` and
/// equality, never `LIKE`, so `%` and `_` in names are ordinary characters,
/// and `/a/b` never matches `/a/bc`.
fn target_clause(node: &str, path: &str, args: &mut Vec<Value>) -> String {
    let text = |s: &str| Value::Text(s.to_string());
    let len = |s: &str| Value::Integer(s.chars().count() as i64);
    let base = path.trim_end_matches('/');
    let exact = format!("{node}:{path}");
    let inside = format!("{node}:{base}/");
    let to_inside = format!("to {inside}");
    // `file.move` and `file.copy` details: `to <location> (<conflict>)`.
    let to_exact: Vec<String> = ALL_CONFLICT_MODES
        .iter()
        .map(|m| format!("to {exact} ({})", crate::http::fileops::conflict_detail(*m)))
        .collect();

    let mut sql = String::from("(target = ? OR substr(target, 1, ?) = ?");
    args.extend([text(&exact), len(&inside), text(&inside)]);
    sql.push_str(" OR (result = 'ok' AND action IN ('file.move', 'file.copy') AND (substr(detail, 1, ?) = ? OR detail IN (");
    args.extend([len(&to_inside), text(&to_inside)]);
    sql.push_str(&vec!["?"; to_exact.len()].join(", "));
    args.extend(to_exact.iter().map(|d| text(d)));
    sql.push_str(")))");
    if let Some(parent) = keepnet_proto::path::parent(path) {
        let parent_prefix = format!("{node}:{}/", parent.trim_end_matches('/'));
        let name = keepnet_proto::path::file_name(path);
        sql.push_str(
            " OR (result = 'ok' AND action = 'file.rename' AND detail = ? \
             AND substr(target, 1, ?) = ? AND instr(substr(target, ?), '/') = 0)",
        );
        args.extend([
            text(&format!("to {name}")),
            len(&parent_prefix),
            text(&parent_prefix),
            Value::Integer(parent_prefix.chars().count() as i64 + 1),
        ]);
    }
    sql.push(')');
    sql
}

/// Newest first, with the optional filters of [`AuditQuery`] (all combined
/// with AND). `limit` is clamped to 1..=500 (default 100). Text matches use
/// `substr` and `instr` rather than `LIKE`, so `%` and `_` in a filter are
/// ordinary characters; the `q` match is case-insensitive for ASCII letters.
/// `result` is `ok` or `error` (anything else matches nothing).
pub fn list_filtered(conn: &Connection, q: &AuditQuery) -> rusqlite::Result<Vec<AuditEntry>> {
    let mut clauses: Vec<String> = Vec::new();
    let mut args: Vec<Value> = Vec::new();
    if let Some(before) = q.before {
        clauses.push("id < ?".into());
        args.push(Value::Integer(before));
    }
    if let Some(action) = q.action.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
        if action.ends_with('.') {
            clauses.push("substr(action, 1, ?) = ?".into());
            args.push(Value::Integer(action.chars().count() as i64));
        } else {
            clauses.push("action = ?".into());
        }
        args.push(Value::Text(action.to_string()));
    }
    if let Some(node) = q.node.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        let prefix = format!("{node}:");
        clauses.push("substr(target, 1, ?) = ?".into());
        args.push(Value::Integer(prefix.chars().count() as i64));
        args.push(Value::Text(prefix));
    }
    if let Some(target) = q.target.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        match parse_target(target) {
            Ok((node, path)) => clauses.push(target_clause(&node, &path, &mut args)),
            // A malformed location matches nothing.
            Err(_) => clauses.push("0".into()),
        }
    }
    match q.result.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
        None => {}
        Some("ok") => clauses.push("result = 'ok'".into()),
        Some("error") => clauses.push("result != 'ok'".into()),
        Some(_) => clauses.push("0".into()),
    }
    if let Some(text) = q.q.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        clauses.push("(instr(lower(target), ?) > 0 OR instr(lower(detail), ?) > 0)".into());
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

    async fn located() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("k.db")).unwrap();
        let rows = [
            // The folder itself, a sibling sharing its prefix, its contents.
            ("file.mkdir", "node-a:/a/b", "ok", ""),
            ("file.mkdir", "node-a:/a/bc", "ok", ""),
            ("file.upload", "node-a:/a/b/f.txt", "ok", "12 bytes"),
            ("file.upload", "node-a:/a/bc/g.txt", "ok", "12 bytes"),
            ("file.upload", "node-ab:/a/b/f.txt", "ok", "12 bytes"),
            // A rename of /a/b/old.txt to new.txt records only the new name.
            ("file.rename", "node-a:/a/b/old.txt", "ok", "to new.txt"),
            ("file.rename", "node-a:/a/bc/old.txt", "ok", "to new.txt"),
            (
                "file.rename",
                "node-a:/a/b/deep/old.txt",
                "ok",
                "to new.txt",
            ),
            ("file.rename", "node-a:/a/b/x.txt", "conflict", "to new.txt"),
            // Moves and copies record the destination in the detail.
            (
                "file.move",
                "node-a:/z/m.txt",
                "ok",
                "to node-a:/a/b/m.txt (ask)",
            ),
            (
                "file.move",
                "node-a:/z/n.txt",
                "ok",
                "to node-a:/a/bc/n.txt (ask)",
            ),
            (
                "file.move",
                "node-a:/z/o.txt",
                "ok",
                "to node-ab:/a/b/o.txt (ask)",
            ),
            (
                "file.copy",
                "node-a:/z/p.txt",
                "ok",
                "to node-a:/a/b/p.txt (replace; any existing item went to the trash)",
            ),
            // A failed move names the destination folder, not an entry.
            (
                "file.move",
                "node-a:/z/q.txt",
                "conflict",
                "to node-a:/a/b (ask)",
            ),
            // A destination with a parenthesis in its name.
            (
                "file.move",
                "node-a:/z/r.txt",
                "ok",
                "to node-a:/a/x (1) (keep_both)",
            ),
            // Wildcards are ordinary characters.
            ("file.upload", "node-a:/w/50%_done.txt", "ok", ""),
            ("file.upload", "node-a:/w/50xxdone.txt", "ok", ""),
            (
                "file.move",
                "node-a:/z/s.txt",
                "ok",
                "to node-a:/w/100%_ok.txt (skip)",
            ),
            (
                "file.move",
                "node-a:/z/t.txt",
                "ok",
                "to node-a:/w/100xxok.txt (skip)",
            ),
        ];
        for (a, t, r, d) in rows {
            record(&db, "owner", a, t, r, d).await;
        }
        (dir, db)
    }

    async fn at(db: &Db, target: &str) -> Vec<String> {
        let q = AuditQuery {
            target: Some(target.into()),
            ..Default::default()
        };
        let mut got = run(db, q).await;
        got.sort();
        got
    }

    #[test]
    fn targets_are_parsed_and_normalized() {
        assert_eq!(
            parse_target(" node-a:/a//b/ ").unwrap(),
            ("node-a".into(), "/a/b".into())
        );
        assert_eq!(
            parse_target("node-a:/c:/x").unwrap(),
            ("node-a".into(), "/C:/x".into())
        );
        for bad in ["", "node-a", "node-a:rel", ":/a", "node-a:/a/../b"] {
            assert!(parse_target(bad).is_err(), "{bad:?}");
        }
    }

    #[tokio::test]
    async fn the_target_filter_matches_a_file_a_folder_and_what_is_inside() {
        let (_dir, db) = located().await;
        // One file: its own rows, and the rename that produced its name.
        assert_eq!(
            at(&db, "node-a:/a/b/f.txt").await,
            ["file.upload node-a:/a/b/f.txt"]
        );
        // A folder: itself, anything inside it at any depth, and what was
        // moved or copied into it. Not `/a/bc`, not another node.
        assert_eq!(
            at(&db, "node-a:/a/b").await,
            [
                "file.copy node-a:/z/p.txt",
                "file.mkdir node-a:/a/b",
                "file.move node-a:/z/m.txt",
                "file.rename node-a:/a/b/deep/old.txt",
                "file.rename node-a:/a/b/old.txt",
                "file.rename node-a:/a/b/x.txt",
                "file.upload node-a:/a/b/f.txt",
            ]
        );
        assert_eq!(
            at(&db, "node-a:/a/bc").await,
            [
                "file.mkdir node-a:/a/bc",
                "file.move node-a:/z/n.txt",
                "file.rename node-a:/a/bc/old.txt",
                "file.upload node-a:/a/bc/g.txt",
            ]
        );
        // The same path on another node is a different location.
        assert_eq!(
            at(&db, "node-ab:/a/b").await,
            [
                "file.move node-a:/z/o.txt",
                "file.upload node-ab:/a/b/f.txt"
            ]
        );
        // A trailing slash and doubled slashes spell the same folder.
        assert_eq!(at(&db, "node-a:/a/b/").await.len(), 7);
    }

    #[tokio::test]
    async fn renames_and_moves_are_found_under_their_new_name() {
        let (_dir, db) = located().await;
        // The renamed file, under the name it has now.
        assert_eq!(
            at(&db, "node-a:/a/b/new.txt").await,
            ["file.rename node-a:/a/b/old.txt"]
        );
        // Not in another folder that shares the new name, and not when the
        // rename failed.
        assert_eq!(
            at(&db, "node-a:/a/bc/new.txt").await,
            ["file.rename node-a:/a/bc/old.txt"]
        );
        assert!(at(&db, "node-a:/a/new.txt").await.is_empty());
        assert_eq!(
            at(&db, "node-a:/a/b/deep/new.txt").await,
            ["file.rename node-a:/a/b/deep/old.txt"]
        );
        // A move or copy destination.
        assert_eq!(
            at(&db, "node-a:/a/b/m.txt").await,
            ["file.move node-a:/z/m.txt"]
        );
        assert_eq!(
            at(&db, "node-a:/a/b/p.txt").await,
            ["file.copy node-a:/z/p.txt"]
        );
        assert!(at(&db, "node-a:/a/b/n.txt").await.is_empty());
        // A failed move's destination is a folder it didn't reach.
        assert!(
            at(&db, "node-a:/a")
                .await
                .iter()
                .all(|g| !g.contains("q.txt"))
        );
        // A name that itself contains " (" isn't taken for its parent.
        assert_eq!(
            at(&db, "node-a:/a/x (1)").await,
            ["file.move node-a:/z/r.txt"]
        );
        assert!(at(&db, "node-a:/a/x").await.is_empty());
    }

    #[tokio::test]
    async fn wildcards_in_the_target_are_literal() {
        let (_dir, db) = located().await;
        assert_eq!(
            at(&db, "node-a:/w/50%_done.txt").await,
            ["file.upload node-a:/w/50%_done.txt"]
        );
        assert_eq!(
            at(&db, "node-a:/w/100%_ok.txt").await,
            ["file.move node-a:/z/s.txt"]
        );
        assert!(at(&db, "node-a:/w/%").await.is_empty());
        assert!(at(&db, "node-a:/%").await.is_empty());
        assert!(at(&db, "node-%:/w/50%_done.txt").await.is_empty());
        // The root holds everything on the node.
        assert_eq!(
            at(&db, "node-a:/").await.len(),
            18,
            "all but the other node's upload"
        );
        // A malformed target matches nothing rather than everything.
        assert!(at(&db, "nonsense").await.is_empty());
    }

    #[tokio::test]
    async fn the_target_filter_combines_and_pages() {
        let (_dir, db) = located().await;
        let q = |action: &str, before: Option<i64>, limit: Option<u32>| AuditQuery {
            target: Some("node-a:/a/b".into()),
            action: Some(action.into()),
            before,
            limit,
            ..Default::default()
        };
        assert_eq!(
            run(&db, q("file.rename", None, None)).await.len(),
            3,
            "target AND action"
        );
        let first = db
            .call(move |c| list_filtered(c, &q("file.", None, Some(2))))
            .await
            .unwrap();
        assert_eq!(first.len(), 2);
        assert!(first[0].id > first[1].id, "newest first");
        let cursor = first[1].id;
        let next = db
            .call(move |c| list_filtered(c, &q("file.", Some(cursor), None)))
            .await
            .unwrap();
        assert_eq!(next.len(), 5);
        assert!(next.iter().all(|e| e.id < cursor));
        let result = AuditQuery {
            target: Some("node-a:/a/b".into()),
            result: Some("error".into()),
            ..Default::default()
        };
        assert_eq!(run(&db, result).await, ["file.rename node-a:/a/b/x.txt"]);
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
