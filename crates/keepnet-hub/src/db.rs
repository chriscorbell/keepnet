//! A small SQLite connection pool (WAL mode) with async access.
//!
//! rusqlite is synchronous, so [`Db::call`] runs the closure on the blocking
//! thread pool with one pooled connection. Schema changes are migrations in
//! `migrations/`, applied in order and tracked with `PRAGMA user_version`.

use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::Semaphore;

/// One migration: its file name without `.sql`, and its statements.
struct Migration {
    name: &'static str,
    sql: &'static str,
}

macro_rules! migration {
    ($name:literal) => {
        Migration {
            name: $name,
            sql: include_str!(concat!("../migrations/", $name, ".sql")),
        }
    };
}

/// Migrations in order. Index + 1 is the `user_version` after applying, so
/// the list must match the files in `migrations/` in file-number order (a
/// test checks it), and a new migration is only ever appended: inserting one
/// before a migration that has already shipped would make upgraded
/// databases skip it.
const MIGRATIONS: &[Migration] = &[
    migration!("0001_init"),
    migration!("0002_index"),
    migration!("0003_previews"),
    migration!("0004_files"),
    migration!("0005_transfers"),
    migration!("0006_prefs_places"),
    migration!("0007_audit_dest"),
    migration!("0008_starred"),
    migration!("0009_transfer_dest"),
];

const POOL_SIZE: usize = 4;

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("database task failed: {0}")]
    Task(String),
}

/// Cloneable handle to the pool.
#[derive(Clone)]
pub struct Db {
    pool: Arc<Pool>,
}

struct Pool {
    path: PathBuf,
    conns: Mutex<Vec<Connection>>,
    permits: Semaphore,
}

fn open_connection(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    Ok(conn)
}

/// One migration [`migrate`] applied.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Applied {
    /// `user_version` before and after.
    from: usize,
    to: usize,
    name: &'static str,
    ms: u64,
}

/// Brings the schema up to date, logging each migration it applies (from
/// and to `user_version`, its name and how long it took) or, when there is
/// nothing to do, one line saying the schema is current, so an upgrade can be
/// checked in the log. Returns what it applied.
fn migrate(conn: &mut Connection) -> rusqlite::Result<Vec<Applied>> {
    let current: usize =
        conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? as usize;
    if current > MIGRATIONS.len() {
        tracing::warn!(
            "the database schema is version {current}, newer than this hub knows ({}); \
             was it opened by a newer release?",
            MIGRATIONS.len()
        );
        return Ok(Vec::new());
    }
    if current == MIGRATIONS.len() {
        tracing::info!("database schema is current (version {current})");
        return Ok(Vec::new());
    }
    let mut applied = Vec::new();
    for (i, m) in MIGRATIONS.iter().enumerate().skip(current) {
        let started = std::time::Instant::now();
        let tx = conn.transaction()?;
        tx.execute_batch(m.sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
        tx.commit()?;
        let step = Applied {
            from: i,
            to: i + 1,
            name: m.name,
            ms: started.elapsed().as_millis() as u64,
        };
        tracing::info!(
            from = step.from,
            to = step.to,
            name = step.name,
            ms = step.ms,
            "applied database migration {} (schema version {} -> {})",
            step.name,
            step.from,
            step.to
        );
        applied.push(step);
    }
    Ok(applied)
}

impl Db {
    /// Opens (creating if needed) the database file and runs migrations.
    pub fn open(path: &Path) -> anyhow::Result<Db> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut first = open_connection(path)?;
        migrate(&mut first)?;
        let mut conns = vec![first];
        for _ in 1..POOL_SIZE {
            conns.push(open_connection(path)?);
        }
        Ok(Db {
            pool: Arc::new(Pool {
                path: path.to_path_buf(),
                conns: Mutex::new(conns),
                permits: Semaphore::new(POOL_SIZE),
            }),
        })
    }

    /// Runs `f` with a pooled connection on the blocking thread pool.
    pub async fn call<T, F>(&self, f: F) -> Result<T, DbError>
    where
        F: FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let permit = self
            .pool
            .permits
            .acquire()
            .await
            .map_err(|e| DbError::Task(e.to_string()))?;
        let pool = self.pool.clone();
        let result = tokio::task::spawn_blocking(move || {
            let mut conn = match pool.conns.lock().expect("db pool poisoned").pop() {
                Some(c) => c,
                None => open_connection(&pool.path)?,
            };
            let out = f(&mut conn);
            pool.conns.lock().expect("db pool poisoned").push(conn);
            out
        })
        .await;
        drop(permit);
        match result {
            Ok(r) => r.map_err(DbError::from),
            Err(e) => Err(DbError::Task(e.to_string())),
        }
    }

    /// The schema version of the open database (for tests and diagnostics).
    pub async fn schema_version(&self) -> Result<usize, DbError> {
        self.call(|c| {
            c.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .map(|v| v as usize)
        })
        .await
    }
}

/// Test helper: a database file at the schema of migration `version` (the
/// number of migrations applied), for `seed` to fill with rows as an older
/// release wrote them. Opening it with [`Db::open`] then migrates it.
#[cfg(test)]
pub fn create_at_version(
    path: &Path,
    version: usize,
    seed: impl FnOnce(&Connection) -> rusqlite::Result<()>,
) {
    let conn = open_connection(path).unwrap();
    for m in &MIGRATIONS[..version] {
        conn.execute_batch(m.sql).unwrap();
    }
    conn.pragma_update(None, "user_version", version as i64)
        .unwrap();
    seed(&conn).unwrap();
}

/// True when a SQLite error is a UNIQUE/PRIMARY KEY constraint violation.
pub fn is_unique_violation(e: &rusqlite::Error) -> bool {
    matches!(
        e,
        rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::ConstraintViolation
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_are_registered_in_file_order() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "sql"))
            .collect();
        files.sort();
        assert_eq!(
            files.len(),
            MIGRATIONS.len(),
            "every file in migrations/ is listed in MIGRATIONS"
        );
        for (file, m) in files.iter().zip(MIGRATIONS) {
            assert_eq!(
                file.file_stem().and_then(|s| s.to_str()),
                Some(m.name),
                "{} is in the wrong place in MIGRATIONS",
                file.display()
            );
            assert_eq!(
                std::fs::read_to_string(file).unwrap(),
                m.sql,
                "{} is in the wrong place in MIGRATIONS",
                file.display()
            );
        }
    }

    #[tokio::test]
    async fn migrates_and_is_wal() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("sub/k.db")).unwrap();
        assert_eq!(db.schema_version().await.unwrap(), MIGRATIONS.len());
        let mode: String = db
            .call(|c| c.pragma_query_value(None, "journal_mode", |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(mode.to_lowercase(), "wal");
        let fk: i64 = db
            .call(|c| c.pragma_query_value(None, "foreign_keys", |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(fk, 1);
        // Re-opening is a no-op migration.
        drop(db);
        let db = Db::open(&dir.path().join("sub/k.db")).unwrap();
        assert_eq!(db.schema_version().await.unwrap(), MIGRATIONS.len());
    }

    // (What `migrate` logs isn't captured here: tracing's per-callsite cache is
    // global, so a scoped subscriber misses lines when other tests open
    // databases at the same time. The log lines are built from the same steps.)
    #[test]
    fn migrate_reports_each_step() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k.db");
        let from = MIGRATIONS.len() - 2;
        create_at_version(&path, from, |_| Ok(()));
        let mut conn = open_connection(&path).unwrap();
        let steps = migrate(&mut conn).unwrap();
        let got: Vec<_> = steps.iter().map(|s| (s.from, s.to, s.name)).collect();
        assert_eq!(
            got,
            vec![
                (from, from + 1, MIGRATIONS[from].name),
                (from + 1, from + 2, MIGRATIONS[from + 1].name),
            ]
        );
        // Nothing left to apply.
        assert!(migrate(&mut conn).unwrap().is_empty());
        // A database from a newer release is left alone.
        conn.pragma_update(None, "user_version", (MIGRATIONS.len() + 1) as i64)
            .unwrap();
        assert!(migrate(&mut conn).unwrap().is_empty());
    }

    #[tokio::test]
    async fn concurrent_calls_share_the_pool() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("k.db")).unwrap();
        let mut tasks = Vec::new();
        for i in 0..32i64 {
            let db = db.clone();
            tasks.push(tokio::spawn(async move {
                db.call(move |c| {
                    c.execute(
                        "INSERT INTO audit_log(at, actor, action) VALUES (?1, 'x', 'y')",
                        [i],
                    )
                })
                .await
            }));
        }
        for t in tasks {
            t.await.unwrap().unwrap();
        }
        let n: i64 = db
            .call(|c| c.query_row("SELECT COUNT(*) FROM audit_log", [], |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(n, 32);
    }
}
