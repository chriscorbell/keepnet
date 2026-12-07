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
    insert_with_dest(conn, actor, action, target, result, detail, None)
}

/// [`insert`] for a successful rename, move or copy: `dest` is where the item
/// ended up (`node:/wire/path`), which the `target` filter searches along
/// with `target`.
pub fn insert_with_dest(
    conn: &Connection,
    actor: &str,
    action: &str,
    target: &str,
    result: &str,
    detail: &str,
    dest: Option<&str>,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO audit_log(at, actor, action, target, result, detail, dest) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![now_ms(), actor, action, target, result, detail, dest],
    )?;
    Ok(())
}

/// Best-effort audit entry: a failure to log is itself logged, never fatal.
pub async fn record(db: &Db, actor: &str, action: &str, target: &str, result: &str, detail: &str) {
    record_with_dest(db, actor, action, target, result, detail, None).await;
}

/// [`record`] with the destination of a successful rename, move or copy.
pub async fn record_with_dest(
    db: &Db,
    actor: &str,
    action: &str,
    target: &str,
    result: &str,
    detail: &str,
    dest: Option<&str>,
) {
    let (actor, action, target, result, detail, dest) = (
        actor.to_string(),
        action.to_string(),
        target.to_string(),
        result.to_string(),
        detail.to_string(),
        dest.map(str::to_string),
    );
    if let Err(e) = db
        .call(move |c| {
            insert_with_dest(
                c,
                &actor,
                &action,
                &target,
                &result,
                &detail,
                dest.as_deref(),
            )
        })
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
/// (already normalized): rows whose target is that location or inside it, plus
/// the changes that put something there (a successful rename, move or copy
/// records where the item went in `dest`; see migrations 0007 and 0009), plus
/// the transfers that took it as their source.
///
/// A transfer's target is `node-a:/src -> node-b:/dir`, which is neither the
/// source path nor inside it, so its own branch matches the targets that start
/// with `node:/path -> `. (Its source's folders match as "inside"; its
/// destination, an item of `dir`, matches through `dest`.)
///
/// Both columns are indexed, and "inside" is the range of strings that start
/// with `node:/path/`: from that prefix up to the same text with its last `/`
/// replaced by the next character (`0`); the transfer form is the same with
/// ` -> ` and its last space replaced by `!`. Comparisons are binary (so exact:
/// the match is case-sensitive, and `%` and `_` are ordinary characters, as
/// there is no `LIKE`), and `/a/b` never matches `/a/bc`.
///
/// `EXPLAIN QUERY PLAN` shows one search of `audit_target_idx` or `audit_dest_idx`
/// per branch, merged as a union (see the test `the_target_filter_uses_its_indexes`).
fn target_clause(node: &str, path: &str, args: &mut Vec<Value>) -> String {
    let exact = format!("{node}:{path}");
    // The root's prefix is `node:/` too, so everything on the node is inside.
    let prefix = format!("{node}:{}/", path.trim_end_matches('/'));
    let upper = format!("{}0", &prefix[..prefix.len() - 1]);
    let source = format!("{exact} -> ");
    let source_upper = format!("{}!", &source[..source.len() - 1]);
    // One indexed lookup per column and shape, so the planner can't pick a
    // walk down the primary key (which is what it does for a `before` cursor,
    // and would read the whole table for a location with few rows). The
    // arguments are pushed in the order of the branches' placeholders.
    let mut branches = Vec::new();
    for col in ["target", "dest"] {
        branches.push(format!("SELECT id FROM audit_log WHERE {col} = ?"));
        branches.push(format!(
            "SELECT id FROM audit_log WHERE {col} >= ? AND {col} < ?"
        ));
        args.extend([
            Value::Text(exact.clone()),
            Value::Text(prefix.clone()),
            Value::Text(upper.clone()),
        ]);
    }
    branches.push("SELECT id FROM audit_log WHERE target >= ? AND target < ?".to_string());
    args.extend([Value::Text(source), Value::Text(source_upper)]);
    format!("id IN ({})", branches.join(" UNION "))
}

/// Newest first, with the optional filters of [`AuditQuery`] (all combined
/// with AND). `limit` is clamped to 1..=500 (default 100). Text matches use
/// `substr` and `instr` rather than `LIKE`, so `%` and `_` in a filter are
/// ordinary characters; the `q` match is case-insensitive for ASCII letters.
/// `result` is `ok` or `error` (anything else matches nothing).
pub fn list_filtered(conn: &Connection, q: &AuditQuery) -> rusqlite::Result<Vec<AuditEntry>> {
    let (sql, args) = filtered_sql(q);
    let mut stmt = conn.prepare(&sql)?;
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

/// The statement and arguments behind [`list_filtered`].
fn filtered_sql(q: &AuditQuery) -> (String, Vec<Value>) {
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
    let sql = format!(
        "SELECT id, at, actor, action, target, result, detail FROM audit_log \
         {where_sql}ORDER BY id DESC LIMIT ?"
    );
    (sql, args)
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

    /// action, target, result, detail, and the `dest` a current hub records.
    type Row = (
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        Option<&'static str>,
    );

    const LOCATED: &[Row] = &[
        // The folder itself, a sibling sharing its prefix, its contents.
        ("file.mkdir", "node-a:/a/b", "ok", "", None),
        ("file.mkdir", "node-a:/a/bc", "ok", "", None),
        ("file.upload", "node-a:/a/b/f.txt", "ok", "12 bytes", None),
        ("file.upload", "node-a:/a/bc/g.txt", "ok", "12 bytes", None),
        ("file.upload", "node-ab:/a/b/f.txt", "ok", "12 bytes", None),
        // A rename of /a/b/old.txt to new.txt records only the new name.
        (
            "file.rename",
            "node-a:/a/b/old.txt",
            "ok",
            "to new.txt",
            Some("node-a:/a/b/new.txt"),
        ),
        (
            "file.rename",
            "node-a:/a/bc/old.txt",
            "ok",
            "to new.txt",
            Some("node-a:/a/bc/new.txt"),
        ),
        (
            "file.rename",
            "node-a:/a/b/deep/old.txt",
            "ok",
            "to new.txt",
            Some("node-a:/a/b/deep/new.txt"),
        ),
        (
            "file.rename",
            "node-a:/a/b/x.txt",
            "conflict",
            "to new.txt",
            None,
        ),
        // Moves and copies record the destination in the detail.
        (
            "file.move",
            "node-a:/z/m.txt",
            "ok",
            "to node-a:/a/b/m.txt (ask)",
            Some("node-a:/a/b/m.txt"),
        ),
        (
            "file.move",
            "node-a:/z/n.txt",
            "ok",
            "to node-a:/a/bc/n.txt (ask)",
            Some("node-a:/a/bc/n.txt"),
        ),
        (
            "file.move",
            "node-a:/z/o.txt",
            "ok",
            "to node-ab:/a/b/o.txt (ask)",
            Some("node-ab:/a/b/o.txt"),
        ),
        (
            "file.copy",
            "node-a:/z/p.txt",
            "ok",
            "to node-a:/a/b/p.txt (replace; any existing item went to the trash)",
            Some("node-a:/a/b/p.txt"),
        ),
        // A failed move names the destination folder, not an entry.
        (
            "file.move",
            "node-a:/z/q.txt",
            "conflict",
            "to node-a:/a/b (ask)",
            None,
        ),
        // A destination with a parenthesis in its name.
        (
            "file.move",
            "node-a:/z/r.txt",
            "ok",
            "to node-a:/a/x (1) (keep_both)",
            Some("node-a:/a/x (1)"),
        ),
        // Wildcards are ordinary characters.
        ("file.upload", "node-a:/w/50%_done.txt", "ok", "", None),
        ("file.upload", "node-a:/w/50xxdone.txt", "ok", "", None),
        (
            "file.move",
            "node-a:/z/s.txt",
            "ok",
            "to node-a:/w/100%_ok.txt (skip)",
            Some("node-a:/w/100%_ok.txt"),
        ),
        (
            "file.move",
            "node-a:/z/t.txt",
            "ok",
            "to node-a:/w/100xxok.txt (skip)",
            Some("node-a:/w/100xxok.txt"),
        ),
    ];

    /// A database written by this version: the rows carry their `dest`.
    async fn located() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("k.db")).unwrap();
        for (a, t, r, d, dest) in LOCATED {
            record_with_dest(&db, "owner", a, t, r, d, *dest).await;
        }
        (dir, db)
    }

    /// The same rows as a release from before the `dest` column wrote them,
    /// opened (and migrated) by this one.
    async fn located_legacy() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k.db");
        crate::db::create_at_version(&path, 6, |c| {
            for (a, t, r, d, _) in LOCATED {
                c.execute(
                    "INSERT INTO audit_log(at, actor, action, target, result, detail) \
                     VALUES (1, 'owner', ?1, ?2, ?3, ?4)",
                    params![a, t, r, d],
                )?;
            }
            Ok(())
        });
        let db = Db::open(&path).unwrap();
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
        for (_dir, db) in [located().await, located_legacy().await] {
            check_the_target_filter_matches_a_file_a_folder_and_what_is_inside(&db).await;
        }
    }

    async fn check_the_target_filter_matches_a_file_a_folder_and_what_is_inside(db: &Db) {
        // One file: its own rows, and the rename that produced its name.
        assert_eq!(
            at(db, "node-a:/a/b/f.txt").await,
            ["file.upload node-a:/a/b/f.txt"]
        );
        // A folder: itself, anything inside it at any depth, and what was
        // moved or copied into it. Not `/a/bc`, not another node.
        assert_eq!(
            at(db, "node-a:/a/b").await,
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
            at(db, "node-a:/a/bc").await,
            [
                "file.mkdir node-a:/a/bc",
                "file.move node-a:/z/n.txt",
                "file.rename node-a:/a/bc/old.txt",
                "file.upload node-a:/a/bc/g.txt",
            ]
        );
        // The same path on another node is a different location.
        assert_eq!(
            at(db, "node-ab:/a/b").await,
            [
                "file.move node-a:/z/o.txt",
                "file.upload node-ab:/a/b/f.txt"
            ]
        );
        // A trailing slash and doubled slashes spell the same folder.
        assert_eq!(at(db, "node-a:/a/b/").await.len(), 7);
    }

    #[tokio::test]
    async fn renames_and_moves_are_found_under_their_new_name() {
        for (_dir, db) in [located().await, located_legacy().await] {
            check_renames_and_moves_are_found_under_their_new_name(&db).await;
        }
    }

    async fn check_renames_and_moves_are_found_under_their_new_name(db: &Db) {
        // The renamed file, under the name it has now.
        assert_eq!(
            at(db, "node-a:/a/b/new.txt").await,
            ["file.rename node-a:/a/b/old.txt"]
        );
        // Not in another folder that shares the new name, and not when the
        // rename failed.
        assert_eq!(
            at(db, "node-a:/a/bc/new.txt").await,
            ["file.rename node-a:/a/bc/old.txt"]
        );
        assert!(at(db, "node-a:/a/new.txt").await.is_empty());
        assert_eq!(
            at(db, "node-a:/a/b/deep/new.txt").await,
            ["file.rename node-a:/a/b/deep/old.txt"]
        );
        // A move or copy destination.
        assert_eq!(
            at(db, "node-a:/a/b/m.txt").await,
            ["file.move node-a:/z/m.txt"]
        );
        assert_eq!(
            at(db, "node-a:/a/b/p.txt").await,
            ["file.copy node-a:/z/p.txt"]
        );
        assert!(at(db, "node-a:/a/b/n.txt").await.is_empty());
        // A failed move's destination is a folder it didn't reach.
        assert!(
            at(db, "node-a:/a")
                .await
                .iter()
                .all(|g| !g.contains("q.txt"))
        );
        // A name that itself contains " (" isn't taken for its parent.
        assert_eq!(
            at(db, "node-a:/a/x (1)").await,
            ["file.move node-a:/z/r.txt"]
        );
        assert!(at(db, "node-a:/a/x").await.is_empty());
    }

    #[tokio::test]
    async fn wildcards_in_the_target_are_literal() {
        for (_dir, db) in [located().await, located_legacy().await] {
            check_wildcards_in_the_target_are_literal(&db).await;
        }
    }

    async fn check_wildcards_in_the_target_are_literal(db: &Db) {
        assert_eq!(
            at(db, "node-a:/w/50%_done.txt").await,
            ["file.upload node-a:/w/50%_done.txt"]
        );
        assert_eq!(
            at(db, "node-a:/w/100%_ok.txt").await,
            ["file.move node-a:/z/s.txt"]
        );
        assert!(at(db, "node-a:/w/%").await.is_empty());
        assert!(at(db, "node-a:/%").await.is_empty());
        assert!(at(db, "node-%:/w/50%_done.txt").await.is_empty());
        // The root holds everything on the node.
        assert_eq!(
            at(db, "node-a:/").await.len(),
            18,
            "all but the other node's upload"
        );
        // A malformed target matches nothing rather than everything.
        assert!(at(db, "nonsense").await.is_empty());
    }

    #[tokio::test]
    async fn the_target_filter_combines_and_pages() {
        for (_dir, db) in [located().await, located_legacy().await] {
            check_the_target_filter_combines_and_pages(&db).await;
        }
    }

    async fn check_the_target_filter_combines_and_pages(db: &Db) {
        let q = |action: &str, before: Option<i64>, limit: Option<u32>| AuditQuery {
            target: Some("node-a:/a/b".into()),
            action: Some(action.into()),
            before,
            limit,
            ..Default::default()
        };
        assert_eq!(
            run(db, q("file.rename", None, None)).await.len(),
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
        assert_eq!(run(db, result).await, ["file.rename node-a:/a/b/x.txt"]);
    }

    async fn dests(db: &Db) -> Vec<(String, Option<String>)> {
        db.call(|c| {
            let mut stmt = c.prepare("SELECT target, dest FROM audit_log ORDER BY id")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect()
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn the_backfill_gives_old_rows_the_dest_a_new_row_gets() {
        let (_a, new) = located().await;
        let (_b, old) = located_legacy().await;
        let (new, old) = (dests(&new).await, dests(&old).await);
        assert_eq!(new, old);
        // Failures and other actions have none; the rest have one.
        assert_eq!(new.iter().filter(|(_, d)| d.is_some()).count(), 10);
    }

    #[tokio::test]
    async fn older_detail_formats_are_backfilled_and_found() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k.db");
        crate::db::create_at_version(&path, 6, |c| {
            let rows = [
                // Before the detail said what happened to an item in the way.
                (
                    "file.copy",
                    "node-a:/z/a.txt",
                    "ok",
                    "to node-a:/d/a.txt (replace)",
                ),
                ("file.move", "node-a:/z/b", "ok", "to node-a:/d/b (replace)"),
                (
                    "file.move",
                    "node-a:/z/c",
                    "ok",
                    "to node-a:/d/c (replace; any existing item went to the trash)",
                ),
                (
                    "file.copy",
                    "node-a:/z/d",
                    "ok",
                    "to node-a:/d/d (keep_both)",
                ),
                // A name that looks like a suffix, and a rename at the root.
                (
                    "file.move",
                    "node-a:/z/e",
                    "ok",
                    "to node-a:/d/e (ask) (skip)",
                ),
                ("file.rename", "node-a:/old", "ok", "to new"),
                ("file.rename", "node-a:/D:/dir/old", "ok", "to 50% (1).txt"),
                // Not successful, and not a change: no dest.
                (
                    "file.copy",
                    "node-a:/z/f",
                    "conflict",
                    "to node-a:/d/f (ask); exists",
                ),
                ("file.upload", "node-a:/d/g", "ok", "to node-a:/d/g (ask)"),
                ("file.rename", "node-a:/z/h", "ok", ""),
                ("file.rename", "node-a:/z/i", "ok", "to "),
            ];
            for (a, t, r, d) in rows {
                c.execute(
                    "INSERT INTO audit_log(at, actor, action, target, result, detail) \
                     VALUES (1, 'owner', ?1, ?2, ?3, ?4)",
                    params![a, t, r, d],
                )?;
            }
            Ok(())
        });
        let db = Db::open(&path).unwrap();
        let dests: Vec<_> = dests(&db)
            .await
            .into_iter()
            .map(|(_, d)| d.unwrap_or_default())
            .collect();
        assert_eq!(
            dests,
            [
                "node-a:/d/a.txt",
                "node-a:/d/b",
                "node-a:/d/c",
                "node-a:/d/d",
                "node-a:/d/e (ask)",
                "node-a:/new",
                "node-a:/D:/dir/50% (1).txt",
                "",
                "",
                "",
                "",
            ]
        );
        // Exact-path and folder queries find the legacy rows.
        assert_eq!(
            at(&db, "node-a:/d/a.txt").await,
            ["file.copy node-a:/z/a.txt"]
        );
        assert_eq!(at(&db, "node-a:/d/b").await, ["file.move node-a:/z/b"]);
        assert_eq!(at(&db, "node-a:/d/c").await, ["file.move node-a:/z/c"]);
        assert_eq!(at(&db, "node-a:/new").await, ["file.rename node-a:/old"]);
        assert_eq!(
            at(&db, "node-a:/D:/dir").await,
            ["file.rename node-a:/D:/dir/old"]
        );
        assert_eq!(
            at(&db, "node-a:/d").await.len(),
            6,
            "five changes and the upload"
        );
    }

    /// Transfer rows as a hub writes them: action, target, result, the `dest`
    /// a current hub records, and the `dest` the backfill gives the same row
    /// from the job records the legacy database below keeps.
    type TransferRow = (
        &'static str,
        &'static str,
        &'static str,
        Option<&'static str>,
        Option<&'static str>,
    );

    const TRANSFERS: &[TransferRow] = &[
        // A copy of a file, a move of a folder, a copy that was renamed.
        (
            "transfer.copy",
            "node-a:/src/a.txt -> node-b:/dst",
            "ok",
            Some("node-b:/dst/a.txt"),
            Some("node-b:/dst/a.txt"),
        ),
        (
            "transfer.move",
            "node-a:/src/dir -> node-b:/dst",
            "ok",
            Some("node-b:/dst/dir"),
            Some("node-b:/dst/dir"),
        ),
        (
            "transfer.copy",
            "node-a:/src/b.txt -> node-b:/dst",
            "ok",
            Some("node-b:/dst/b (2).txt"),
            Some("node-b:/dst/b (2).txt"),
        ),
        // The same source copied over itself twice: both jobs agree.
        (
            "transfer.copy",
            "node-a:/src/e.txt -> node-b:/dst",
            "ok",
            Some("node-b:/dst/e.txt"),
            Some("node-b:/dst/e.txt"),
        ),
        (
            "transfer.copy",
            "node-a:/src/e.txt -> node-b:/dst",
            "ok",
            Some("node-b:/dst/e.txt"),
            Some("node-b:/dst/e.txt"),
        ),
        // Failed: nothing arrived anywhere.
        (
            "transfer.copy",
            "node-a:/src/c.txt -> node-b:/dst",
            "io",
            None,
            None,
        ),
        // Its job was dismissed.
        (
            "transfer.copy",
            "node-a:/src/gone.txt -> node-b:/dst",
            "ok",
            Some("node-b:/dst/gone.txt"),
            None,
        ),
        // Two jobs with this source and folder ended differently; which row is
        // which can't be told, so the backfill leaves both.
        (
            "transfer.copy",
            "node-a:/src/d.txt -> node-b:/dst",
            "ok",
            Some("node-b:/dst/d.txt"),
            None,
        ),
        (
            "transfer.copy",
            "node-a:/src/d.txt -> node-b:/dst",
            "ok",
            Some("node-b:/dst/d (2).txt"),
            None,
        ),
        // Copied twice into one folder; the first job (saved as g.txt) was
        // dismissed, the second (saved as "g (2).txt") is left. One job for
        // two rows: the first row must not take the second's path, and which
        // row is which can't be told, so both stay empty.
        (
            "transfer.copy",
            "node-a:/src/g.txt -> node-b:/dst",
            "ok",
            Some("node-b:/dst/g.txt"),
            None,
        ),
        (
            "transfer.copy",
            "node-a:/src/g.txt -> node-b:/dst",
            "ok",
            Some("node-b:/dst/g (2).txt"),
            None,
        ),
        // Only a copy's job is left, not a move's.
        (
            "transfer.move",
            "node-a:/src/f.txt -> node-b:/dst",
            "ok",
            Some("node-b:/dst/f.txt"),
            None,
        ),
        // Between folders of one node.
        (
            "transfer.copy",
            "node-b:/dst/a.txt -> node-b:/other",
            "ok",
            Some("node-b:/other/a.txt"),
            Some("node-b:/other/a.txt"),
        ),
    ];

    async fn transfers() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("k.db")).unwrap();
        for (a, t, r, dest, _) in TRANSFERS {
            record_with_dest(&db, "owner", a, t, r, "", *dest).await;
        }
        (dir, db)
    }

    /// The same rows as a release from before transfers recorded `dest`, with
    /// the job records it kept (all but the dismissed job's), migrated by this
    /// one.
    async fn transfers_legacy() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k.db");
        crate::db::create_at_version(&path, 7, |c| {
            for (id, name) in [("na", "node-a"), ("nb", "node-b")] {
                c.execute(
                    "INSERT INTO nodes(id, name, credential_hash, enrolled_at) \
                     VALUES (?1, ?2, 'x', 1)",
                    params![id, name],
                )?;
            }
            // job, kind, source node, dest node, dest dir, then the item's
            // source, status and final path.
            let items = [
                (
                    "j1",
                    "copy",
                    "na",
                    "nb",
                    "/dst",
                    "/src/a.txt",
                    "done",
                    Some("/dst/a.txt"),
                ),
                (
                    "j2",
                    "move",
                    "na",
                    "nb",
                    "/dst",
                    "/src/dir",
                    "done",
                    Some("/dst/dir"),
                ),
                (
                    "j3",
                    "copy",
                    "na",
                    "nb",
                    "/dst",
                    "/src/b.txt",
                    "done",
                    Some("/dst/b (2).txt"),
                ),
                (
                    "j4",
                    "copy",
                    "na",
                    "nb",
                    "/dst",
                    "/src/e.txt",
                    "done",
                    Some("/dst/e.txt"),
                ),
                (
                    "j5",
                    "copy",
                    "na",
                    "nb",
                    "/dst",
                    "/src/e.txt",
                    "done",
                    Some("/dst/e.txt"),
                ),
                (
                    "j6",
                    "copy",
                    "na",
                    "nb",
                    "/dst",
                    "/src/c.txt",
                    "failed",
                    None,
                ),
                (
                    "j7",
                    "copy",
                    "na",
                    "nb",
                    "/dst",
                    "/src/d.txt",
                    "done",
                    Some("/dst/d.txt"),
                ),
                (
                    "j8",
                    "copy",
                    "na",
                    "nb",
                    "/dst",
                    "/src/d.txt",
                    "done",
                    Some("/dst/d (2).txt"),
                ),
                (
                    "j9",
                    "copy",
                    "na",
                    "nb",
                    "/dst",
                    "/src/f.txt",
                    "done",
                    Some("/dst/f.txt"),
                ),
                (
                    "j10",
                    "copy",
                    "nb",
                    "nb",
                    "/other",
                    "/dst/a.txt",
                    "done",
                    Some("/other/a.txt"),
                ),
                (
                    "j11",
                    "copy",
                    "na",
                    "nb",
                    "/dst",
                    "/src/g.txt",
                    "done",
                    Some("/dst/g (2).txt"),
                ),
            ];
            for (job, kind, sn, dn, dir, source, status, dest) in items {
                c.execute(
                    "INSERT INTO transfer_jobs(id, kind, source_node_id, dest_node_id, \
                     dest_dir, state, created_at, updated_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, 'done', 1, 1)",
                    params![job, kind, sn, dn, dir],
                )?;
                c.execute(
                    "INSERT INTO transfer_items(job_id, idx, source, name, kind, status, \
                     conflict, receive_id, dest) \
                     VALUES (?1, 0, ?2, 'n', 'file', ?3, 'ask', ?1, ?4)",
                    params![job, source, status, dest],
                )?;
            }
            for (a, t, r, _, _) in TRANSFERS {
                c.execute(
                    "INSERT INTO audit_log(at, actor, action, target, result, detail) \
                     VALUES (1, 'owner', ?1, ?2, ?3, '')",
                    params![a, t, r],
                )?;
            }
            Ok(())
        });
        let db = Db::open(&path).unwrap();
        (dir, db)
    }

    #[tokio::test]
    async fn the_transfer_backfill_fills_what_a_current_hub_writes_and_no_more() {
        let (_a, new) = transfers().await;
        let (_b, old) = transfers_legacy().await;
        let (new, old) = (dests(&new).await, dests(&old).await);
        assert_eq!(new.len(), TRANSFERS.len());
        assert_eq!(old.len(), TRANSFERS.len());
        for (i, (_, _, _, written, backfilled)) in TRANSFERS.iter().enumerate() {
            assert_eq!(new[i].1.as_deref(), *written, "new row {i}");
            assert_eq!(old[i].1.as_deref(), *backfilled, "backfilled row {i}");
        }
        // Rows that don't need the backfill are the same either way.
        assert_eq!(new[0], old[0]);
    }

    #[tokio::test]
    async fn the_target_filter_finds_a_transfer_at_its_source_and_its_destination() {
        for (_dir, db) in [transfers().await, transfers_legacy().await] {
            // The source file itself, not another file in its folder.
            assert_eq!(
                at(&db, "node-a:/src/a.txt").await,
                ["transfer.copy node-a:/src/a.txt -> node-b:/dst"]
            );
            // The source folder, and the source's folder's parents.
            assert_eq!(
                at(&db, "node-a:/src/dir").await,
                ["transfer.move node-a:/src/dir -> node-b:/dst"]
            );
            assert_eq!(at(&db, "node-a:/src").await.len(), TRANSFERS.len() - 1);
            assert_eq!(at(&db, "node-a:/").await.len(), TRANSFERS.len() - 1);
            // A source path that is only a prefix of another source.
            assert!(at(&db, "node-a:/src/a").await.is_empty());
            // The destination file, under the name it was saved as.
            assert_eq!(
                at(&db, "node-b:/dst/a.txt").await,
                [
                    "transfer.copy node-a:/src/a.txt -> node-b:/dst",
                    "transfer.copy node-b:/dst/a.txt -> node-b:/other",
                ],
                "the first arrived here; the second took it as its source"
            );
            assert_eq!(
                at(&db, "node-b:/dst/b (2).txt").await,
                ["transfer.copy node-a:/src/b.txt -> node-b:/dst"]
            );
            assert!(at(&db, "node-b:/dst/b.txt").await.is_empty());
            assert_eq!(
                at(&db, "node-b:/other/a.txt").await,
                ["transfer.copy node-b:/dst/a.txt -> node-b:/other"]
            );
            // A failed transfer arrived nowhere.
            assert!(at(&db, "node-b:/dst/c.txt").await.is_empty());
            assert_eq!(
                at(&db, "node-a:/src/c.txt").await,
                ["transfer.copy node-a:/src/c.txt -> node-b:/dst"]
            );
        }
    }

    #[tokio::test]
    async fn the_target_filter_finds_a_transfer_at_its_destination_folder() {
        let (_dir, db) = transfers().await;
        // Everything that arrived in /dst, and what left it for /other.
        let got = at(&db, "node-b:/dst").await;
        assert_eq!(got.len(), TRANSFERS.len() - 1, "{got:?}");
        assert!(got.iter().all(|g| !g.contains("c.txt")), "{got:?}");
        assert_eq!(
            at(&db, "node-b:/other").await,
            ["transfer.copy node-b:/dst/a.txt -> node-b:/other"]
        );
        // The destination node's root holds all that arrived (not the failed one).
        assert_eq!(at(&db, "node-b:/").await.len(), TRANSFERS.len() - 1);
        // A backfilled database finds the transfers that have a job.
        let (_dir, old) = transfers_legacy().await;
        let got = at(&old, "node-b:/dst").await;
        assert!(got.iter().any(|g| g.contains("b.txt")), "{got:?}");
        assert!(got.iter().all(|g| !g.contains("gone.txt")), "{got:?}");
    }

    #[tokio::test]
    async fn a_target_match_is_exact_not_case_folded() {
        let (_dir, db) = located().await;
        assert!(at(&db, "node-a:/A/B/f.txt").await.is_empty());
        assert!(at(&db, "Node-a:/a/b/f.txt").await.is_empty());
        assert!(at(&db, "node-a:/a/b/M.txt").await.is_empty());
    }

    /// `target_clause` must let SQLite use the two indexes, whatever else the
    /// query filters on, rather than scan the table.
    #[tokio::test]
    async fn the_target_filter_uses_its_indexes() {
        let (_dir, db) = located().await;
        let plans = db
            .call(|c| {
                let mut plans = Vec::new();
                for (before, action) in [
                    (None, None),
                    (Some(100), None),
                    (Some(100), Some("file.")),
                    (None, Some("file.rename")),
                ] {
                    let q = AuditQuery {
                        target: Some("node-a:/a/b".into()),
                        before,
                        action: action.map(Into::into),
                        ..Default::default()
                    };
                    let (sql, args) = filtered_sql(&q);
                    let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
                    let rows = stmt.query_map(params_from_iter(args), |r| r.get::<_, String>(3))?;
                    plans.push(rows.collect::<Result<Vec<_>, _>>()?.join(" | "));
                }
                Ok(plans)
            })
            .await
            .unwrap();
        for plan in plans {
            assert!(!plan.contains("SCAN audit_log"), "{plan}");
            for (index, times) in [
                ("COVERING INDEX audit_target_idx (target=?)", 1),
                // The "inside" range and the transfer-source range.
                ("COVERING INDEX audit_target_idx (target>? AND target<?)", 2),
                ("COVERING INDEX audit_dest_idx (dest=?)", 1),
                ("COVERING INDEX audit_dest_idx (dest>? AND dest<?)", 1),
            ] {
                assert_eq!(plan.matches(index).count(), times, "{index} in {plan}");
            }
        }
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
