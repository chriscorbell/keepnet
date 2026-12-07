//! The `index.db` database: schema, one serialized writer connection and a
//! small pool of read-only connections, plus the row encodings both the
//! ingest and search code use.
//!
//! The schema is in `schema.sql` (read it first). The index is derived data:
//! when `user_version` doesn't match [`SCHEMA_VERSION`], the file is deleted
//! and recreated empty, and agents re-send everything.

use crate::db::DbError;
use keepnet_proto::{EntryKind, FileCategory, FileEntry, path};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::Semaphore;

/// Bump when `schema.sql` or [`super::search::SEARCH_SCHEMA`] changes.
pub const SCHEMA_VERSION: i64 = 4;
const SCHEMA: &str = include_str!("schema.sql");
/// Reader connections in the pool.
pub const READERS: usize = 4;

/// Cloneable handle to `index.db`.
#[derive(Clone)]
pub struct IndexStore {
    inner: Arc<Inner>,
}

struct Inner {
    path: PathBuf,
    /// The one writer. Writes are serialized: `write_gate` keeps waiting
    /// writers off the blocking pool.
    writer: Mutex<Connection>,
    write_gate: tokio::sync::Mutex<()>,
    readers: Mutex<Vec<Connection>>,
    read_permits: Arc<Semaphore>,
    /// Places for searches ([`super::search::MAX_CONCURRENT_SEARCHES`]),
    /// which share `readers` with everything else.
    search_slots: Arc<Semaphore>,
}

fn tune(conn: &Connection) -> rusqlite::Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(10))?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    // 64 MiB page cache per connection, and memory-mapped reads.
    conn.pragma_update(None, "cache_size", -65_536)?;
    conn.pragma_update(None, "mmap_size", 1_i64 << 30)?;
    Ok(())
}

fn open_writer(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    tune(&conn)?;
    Ok(conn)
}

fn open_reader(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    )?;
    tune(&conn)?;
    Ok(conn)
}

fn remove_db_files(path: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let mut p = path.as_os_str().to_owned();
        p.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(p));
    }
}

/// Opens the writer, recreating the file when its schema is from another
/// version.
fn open_and_migrate(path: &Path) -> anyhow::Result<Connection> {
    let conn = open_writer(path)?;
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let conn = if version != 0 && version != SCHEMA_VERSION {
        tracing::warn!(
            "index database {} has schema {version}, this hub uses {SCHEMA_VERSION}; rebuilding the index",
            path.display()
        );
        drop(conn);
        remove_db_files(path);
        open_writer(path)?
    } else {
        conn
    };
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version == 0 {
        conn.execute_batch(&format!(
            "BEGIN;\n{SCHEMA}\n{}\nPRAGMA user_version = {SCHEMA_VERSION};\nCOMMIT;",
            super::search::SEARCH_SCHEMA
        ))?;
    }
    // Additive indexes (see `largest::LARGEST_SCHEMA`): every open, no version bump.
    conn.execute_batch(super::largest::LARGEST_SCHEMA)?;
    Ok(conn)
}

impl IndexStore {
    /// Opens (creating if needed) the index database at `path`.
    pub fn open(path: &Path) -> anyhow::Result<IndexStore> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let writer = open_and_migrate(path)?;
        let mut readers = Vec::with_capacity(READERS);
        for _ in 0..READERS {
            readers.push(open_reader(path)?);
        }
        Ok(IndexStore {
            inner: Arc::new(Inner {
                path: path.to_path_buf(),
                writer: Mutex::new(writer),
                write_gate: tokio::sync::Mutex::new(()),
                readers: Mutex::new(readers),
                read_permits: Arc::new(Semaphore::new(READERS)),
                search_slots: Arc::new(Semaphore::new(super::search::MAX_CONCURRENT_SEARCHES)),
            }),
        })
    }

    /// The places searches of this index wait for before taking a reader.
    pub(crate) fn search_slots(&self) -> Arc<Semaphore> {
        self.inner.search_slots.clone()
    }

    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// Runs `f` with the writer connection on the blocking pool. Writes are
    /// serialized. Keep each call short (one batch per transaction): readers
    /// never wait for it (WAL), but other writes do.
    pub async fn write<T, F>(&self, f: F) -> Result<T, DbError>
    where
        F: FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let _gate = self.inner.write_gate.lock().await;
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let mut conn = inner.writer.lock().expect("index writer poisoned");
            f(&mut conn)
        })
        .await
        .map_err(|e| DbError::Task(e.to_string()))?
        .map_err(DbError::from)
    }

    /// Runs `f` with a read-only connection on the blocking pool.
    pub async fn read<T, F>(&self, f: F) -> Result<T, DbError>
    where
        F: FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
        T: Send + 'static,
    {
        // Owned permit, moved into the blocking job: if the caller drops this
        // future, the job keeps running and keeps its slot until it ends, so
        // the pool never grows past its size.
        let permit = self
            .inner
            .read_permits
            .clone()
            .acquire_owned()
            .await
            .map_err(|e| DbError::Task(e.to_string()))?;
        let inner = self.inner.clone();
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let conn = match inner.readers.lock().expect("index readers poisoned").pop() {
                Some(c) => c,
                None => open_reader(&inner.path)?,
            };
            let out = f(&conn);
            inner
                .readers
                .lock()
                .expect("index readers poisoned")
                .push(conn);
            out
        })
        .await;
        match result {
            Ok(r) => r.map_err(DbError::from),
            Err(e) => Err(DbError::Task(e.to_string())),
        }
    }
}

// --- Row encodings --------------------------------------------------------

pub const KIND_FILE: i64 = 0;
pub const KIND_DIR: i64 = 1;
pub const KIND_OTHER: i64 = 2;

pub const FLAG_SYMLINK: i64 = 1;
pub const FLAG_HIDDEN: i64 = 2;

pub fn kind_code(kind: EntryKind) -> i64 {
    match kind {
        EntryKind::File => KIND_FILE,
        EntryKind::Dir => KIND_DIR,
        EntryKind::Other | EntryKind::Unknown => KIND_OTHER,
    }
}

pub fn kind_from_code(code: i64) -> EntryKind {
    match code {
        KIND_FILE => EntryKind::File,
        KIND_DIR => EntryKind::Dir,
        _ => EntryKind::Other,
    }
}

/// Stable integer codes for [`FileCategory`] (stored, so never renumber).
pub fn category_code(c: FileCategory) -> i64 {
    match c {
        FileCategory::Folder => 0,
        FileCategory::Image => 1,
        FileCategory::Video => 2,
        FileCategory::Audio => 3,
        FileCategory::Document => 4,
        FileCategory::Code => 5,
        FileCategory::Archive => 6,
        FileCategory::Other | FileCategory::Unknown => 7,
    }
}

pub fn category_from_code(code: i64) -> FileCategory {
    match code {
        0 => FileCategory::Folder,
        1 => FileCategory::Image,
        2 => FileCategory::Video,
        3 => FileCategory::Audio,
        4 => FileCategory::Document,
        5 => FileCategory::Code,
        6 => FileCategory::Archive,
        _ => FileCategory::Other,
    }
}

/// Lower-case extension without the dot, `""` when there is none. Same rule
/// as [`FileCategory::from_name`]: a leading-dot name has no extension.
pub fn ext_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext.to_lowercase(),
        _ => String::new(),
    }
}

/// `(parent, name)` columns for a canonical wire path; `("", "")` for `/`.
pub fn split_path(wire: &str) -> (String, String) {
    match path::parent(wire) {
        None => (String::new(), String::new()),
        Some(p) => (p.to_string(), path::file_name(wire).to_string()),
    }
}

/// The wire path of a row.
pub fn join_path(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        "/".to_string()
    } else {
        path::join(parent, name)
    }
}

/// The SQL condition (with `?N` placeholders starting at `first_param`)
/// selecting every row strictly below folder `dir`: `parent = dir` or
/// `parent` under `dir/`. Use with [`below_bounds`]. Written as one range
/// `[dir, dir0)` (which the `entries_loc` index can seek) plus a filter that
/// drops siblings such as `dir-x` or `dir.b` inside that range; an `OR` of
/// the two cases would make SQLite scan the whole node.
///
/// Example: `format!("nkey = ?1 AND {}", below_sql(2))` with params
/// `(nkey, dir, lo, hi)`.
pub fn below_sql(first_param: usize) -> String {
    let (a, b, c) = (first_param, first_param + 1, first_param + 2);
    format!("(parent >= ?{a} AND parent < ?{c} AND (parent = ?{a} OR parent >= ?{b}))")
}

/// The `(dir, lo, hi)` parameters for [`below_sql`]. For `/` every non-root
/// row matches.
pub fn below_bounds(dir: &str) -> (String, String, String) {
    if dir == "/" {
        // parent = '/' or any parent starting with '/' (all real rows).
        ("/".into(), "/".into(), "0".into())
    } else {
        // '0' is the character after '/'.
        (dir.to_string(), format!("{dir}/"), format!("{dir}0"))
    }
}

/// The compact key for a node, creating it when `create` is set.
pub fn node_key(conn: &Connection, node_id: &str, create: bool) -> rusqlite::Result<Option<i64>> {
    if let Some(k) = conn
        .query_row(
            "SELECT nkey FROM index_nodes WHERE node_id = ?1",
            [node_id],
            |r| r.get(0),
        )
        .optional()?
    {
        return Ok(Some(k));
    }
    if !create {
        return Ok(None);
    }
    conn.execute("INSERT INTO index_nodes(node_id) VALUES (?1)", [node_id])?;
    Ok(Some(conn.last_insert_rowid()))
}

/// Columns [`row_to_entry`] expects, in order.
pub const ENTRY_COLS: &str = "parent, name, kind, category, size, mtime, flags";

/// Builds a [`FileEntry`] from a row selected with [`ENTRY_COLS`] (starting
/// at column `at`).
pub fn row_to_entry(r: &Row<'_>, at: usize) -> rusqlite::Result<FileEntry> {
    let parent: String = r.get(at)?;
    let name: String = r.get(at + 1)?;
    let kind = kind_from_code(r.get(at + 2)?);
    let category = category_from_code(r.get(at + 3)?);
    let size: i64 = r.get(at + 4)?;
    let mtime: Option<i64> = r.get(at + 5)?;
    let flags: i64 = r.get(at + 6)?;
    let path = join_path(&parent, &name);
    let mut e = FileEntry::new(name, path, kind, size.max(0) as u64);
    e.category = category;
    e.mtime_ms = mtime;
    e.is_symlink = flags & FLAG_SYMLINK != 0;
    e.hidden = flags & FLAG_HIDDEN != 0;
    Ok(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_helpers() {
        assert_eq!(split_path("/"), ("".into(), "".into()));
        assert_eq!(split_path("/a"), ("/".into(), "a".into()));
        assert_eq!(split_path("/a/b c"), ("/a".into(), "b c".into()));
        assert_eq!(join_path("", ""), "/");
        assert_eq!(join_path("/", "a"), "/a");
        assert_eq!(join_path("/a", "b"), "/a/b");
        assert_eq!(ext_of("x.TAR.gz"), "gz");
        assert_eq!(ext_of(".bashrc"), "");
        assert_eq!(ext_of("README"), "");
        for c in [
            FileCategory::Folder,
            FileCategory::Image,
            FileCategory::Video,
            FileCategory::Audio,
            FileCategory::Document,
            FileCategory::Code,
            FileCategory::Archive,
            FileCategory::Other,
        ] {
            assert_eq!(category_from_code(category_code(c)), c);
        }
    }

    #[tokio::test]
    async fn opens_migrates_and_rebuilds_on_version_change() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("index.db");
        let s = IndexStore::open(&p).unwrap();
        s.write(|c| {
            let k = node_key(c, "n1", true)?.unwrap();
            c.execute(
                "INSERT INTO entries(nkey, parent, name, kind, category) VALUES (?1, '/srv', 'report.pdf', 0, 4)",
                [k],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let hits: i64 = s
            .read(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM entries_fts WHERE entries_fts MATCH '\"port\"'",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(hits, 1);
        // Subtree bounds.
        let (d, lo, hi) = below_bounds("/srv");
        let n: i64 = s
            .read(move |c| {
                c.query_row(
                    &format!(
                        "SELECT COUNT(*) FROM entries WHERE nkey = 1 AND {}",
                        below_sql(1)
                    ),
                    rusqlite::params![d, lo, hi],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(n, 1);
        // Siblings sharing the prefix stay out, and the index is used.
        let n: i64 = s
            .write(|c| {
                for (p, nm) in [("/srv-x", "a"), ("/srv.b", "a"), ("/srv/sub", "b"), ("/srvz", "c")] {
                    c.execute(
                        "INSERT INTO entries(nkey, parent, name, kind, category) VALUES (1, ?1, ?2, 0, 7)",
                        [p, nm],
                    )?;
                }
                let (d, lo, hi) = below_bounds("/srv");
                let plan: String = c.query_row(
                    &format!("EXPLAIN QUERY PLAN SELECT id FROM entries WHERE nkey = ?1 AND {}", below_sql(2)),
                    rusqlite::params![1, d, lo, hi],
                    |r| r.get(3),
                )?;
                assert!(plan.contains("parent>") || plan.contains("parent>?"), "{plan}");
                c.query_row(
                    &format!("SELECT COUNT(*) FROM entries WHERE nkey = ?1 AND {}", below_sql(2)),
                    rusqlite::params![1, d, lo, hi],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(n, 2, "report.pdf and sub/b");
        drop(s);
        // A different schema version is rebuilt empty.
        {
            let c = Connection::open(&p).unwrap();
            c.pragma_update(None, "user_version", 999).unwrap();
        }
        let s = IndexStore::open(&p).unwrap();
        let n: i64 = s
            .read(|c| c.query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(n, 0);
    }
}
