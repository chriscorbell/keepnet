//! SQLite access for jobs, their items and the per-file manifest. Every
//! function takes a connection and runs inside `Db::call`.

use super::model::*;
use super::trail::{AuditRow, JobFacts};
use keepnet_proto::api::{TransferItemStatus, TransferKind};
use keepnet_proto::{EntryKind, ErrorBody};
use rusqlite::{Connection, OptionalExtension, Row, params};

/// What to write for a job: its own columns and the items that changed.
pub struct Snapshot {
    pub job: JobData,
    pub items: Vec<ItemData>,
    pub totals: (u64, u64, u64, u64),
    /// The source path of the item being worked on.
    pub current: Option<String>,
    /// Audit rows of items that ended: `(item idx, row)`. Written in the
    /// same transaction as the items.
    pub audits: Vec<(usize, AuditRow)>,
}

/// Takes what needs saving and clears the dirty flags (the caller puts
/// them back if the write fails).
pub fn take_snapshot(d: &mut JobData) -> Snapshot {
    let totals = (
        d.items.iter().map(|i| i.bytes_total).sum(),
        d.items.iter().map(|i| i.bytes_done).sum(),
        d.items.iter().map(|i| i.files_total).sum(),
        d.items.iter().map(|i| i.files_done).sum(),
    );
    let current = d
        .current_item
        .and_then(|i| d.items.get(i))
        .map(|i| i.source.clone());
    let items: Vec<ItemData> = d.items.iter().filter(|i| i.dirty).cloned().collect();
    let facts = JobFacts::of(d);
    let audits = items
        .iter()
        .filter(|i| i.audit_due)
        .map(|i| (i.idx, AuditRow::of(&facts, i)))
        .collect();
    for i in d.items.iter_mut() {
        i.dirty = false;
        i.audit_due = false;
    }
    d.dirty = false;
    let mut job = d.clone();
    job.items = Vec::new();
    Snapshot {
        job,
        items,
        totals,
        current,
        audits,
    }
}

const ITEM_COLS: &str = "job_id, idx, source, name, kind, status, conflict, receive_id, stage_open, \
     dirs_made, scanned, size, mtime_ms, mode, dest, existing_json, bytes_total, bytes_done, \
     partial_bytes, files_total, files_done, files_failed, left_out, source_kept_json, error_json, failures_json, \
     finishing";

fn write_item(c: &Connection, job_id: &str, i: &ItemData) -> rusqlite::Result<()> {
    c.execute(
        &format!(
            "INSERT INTO transfer_items({ITEM_COLS}) VALUES \
             (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27) \
             ON CONFLICT(job_id, idx) DO UPDATE SET source=excluded.source, name=excluded.name, \
             kind=excluded.kind, status=excluded.status, conflict=excluded.conflict, \
             receive_id=excluded.receive_id, stage_open=excluded.stage_open, \
             dirs_made=excluded.dirs_made, scanned=excluded.scanned, size=excluded.size, \
             mtime_ms=excluded.mtime_ms, mode=excluded.mode, dest=excluded.dest, \
             existing_json=excluded.existing_json, bytes_total=excluded.bytes_total, \
             bytes_done=excluded.bytes_done, partial_bytes=excluded.partial_bytes, files_total=excluded.files_total, \
             files_done=excluded.files_done, files_failed=excluded.files_failed, \
             left_out=excluded.left_out, source_kept_json=excluded.source_kept_json, \
             error_json=excluded.error_json, failures_json=excluded.failures_json, \
             finishing=excluded.finishing"
        ),
        params![
            job_id,
            i.idx as i64,
            i.source,
            i.name,
            enum_str(&i.kind),
            enum_str(&i.status),
            enum_str(&i.conflict),
            i.receive_id,
            i.stage_open,
            i.dirs_made,
            i.scanned,
            i.size as i64,
            i.mtime_ms,
            i.mode,
            i.dest,
            json(&i.existing),
            i.bytes_total as i64,
            i.bytes_done as i64,
            i.partial as i64,
            i.files_total as i64,
            i.files_done as i64,
            i.files_failed as i64,
            i.left_out as i64,
            json(&i.source_kept),
            json(&i.error),
            if i.failures.is_empty() {
                None
            } else {
                serde_json::to_string(&i.failures).ok()
            },
            i.finishing,
        ],
    )?;
    Ok(())
}

/// Inserts a new job with its items (and nothing else).
pub fn insert_job(c: &mut Connection, d: &JobData) -> rusqlite::Result<()> {
    let tx = c.transaction()?;
    tx.execute(
        "INSERT INTO transfer_jobs(id, kind, source_node_id, dest_node_id, dest_dir, state, \
         created_at, updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?7)",
        params![
            d.id,
            enum_str(&d.kind),
            d.source_node_id,
            d.dest_node_id,
            d.dest_dir,
            enum_str(&d.state),
            d.created_at_ms,
        ],
    )?;
    for i in &d.items {
        write_item(&tx, &d.id, i)?;
    }
    tx.commit()
}

/// Writes a snapshot.
pub fn save(c: &mut Connection, s: &Snapshot) -> rusqlite::Result<()> {
    let tx = c.transaction()?;
    let d = &s.job;
    tx.execute(
        "UPDATE transfer_jobs SET state=?2, phase=?3, current=?4, waiting_for=?5, error_json=?6, \
         bytes_total=?7, bytes_done=?8, files_total=?9, files_done=?10, updated_at=?11, finished_at=?12 \
         WHERE id=?1",
        params![
            d.id,
            enum_str(&d.state),
            d.phase.as_ref().map(enum_str),
            s.current,
            d.waiting_for,
            json(&d.error),
            s.totals.0 as i64,
            s.totals.1 as i64,
            s.totals.2 as i64,
            s.totals.3 as i64,
            d.updated_at_ms,
            d.finished_at_ms,
        ],
    )?;
    for i in &s.items {
        write_item(&tx, &d.id, i)?;
    }
    // An item's audit row commits together with the item as ended: after a
    // crash either both are there (the item is never run again) or neither
    // (the item runs again and writes the row once).
    for (_, row) in &s.audits {
        row.insert(&tx)?;
    }
    tx.commit()
}

fn item_from_row(r: &Row<'_>) -> rusqlite::Result<(String, ItemData)> {
    let status: String = r.get(5)?;
    let conflict: String = r.get(6)?;
    let kind: String = r.get(4)?;
    Ok((
        r.get(0)?,
        ItemData {
            idx: r.get::<_, i64>(1)?.max(0) as usize,
            source: r.get(2)?,
            name: r.get(3)?,
            kind: enum_from(&kind).unwrap_or(EntryKind::File),
            status: enum_from(&status).unwrap_or(TransferItemStatus::Pending),
            conflict: enum_from(&conflict).unwrap_or_default(),
            receive_id: r.get(7)?,
            stage_open: r.get(8)?,
            dirs_made: r.get(9)?,
            scanned: r.get(10)?,
            size: r.get::<_, i64>(11)?.max(0) as u64,
            mtime_ms: r.get(12)?,
            mode: r.get(13)?,
            dest: r.get(14)?,
            existing: from_json(r.get(15)?),
            bytes_total: r.get::<_, i64>(16)?.max(0) as u64,
            bytes_done: r.get::<_, i64>(17)?.max(0) as u64,
            partial: r.get::<_, i64>(18)?.max(0) as u64,
            files_total: r.get::<_, i64>(19)?.max(0) as u64,
            files_done: r.get::<_, i64>(20)?.max(0) as u64,
            files_failed: r.get::<_, i64>(21)?.max(0) as u64,
            left_out: r.get::<_, i64>(22)?.max(0) as u64,
            source_kept: from_json(r.get(23)?),
            error: from_json(r.get(24)?),
            failures: from_json(r.get(25)?).unwrap_or_default(),
            finishing: r.get(26)?,
            dirty: false,
            audit_due: false,
        },
    ))
}

/// Every job, with the names of its nodes. Jobs that were `running` go back
/// to `queued`: whatever process ran them is gone.
pub fn load_jobs(c: &mut Connection) -> rusqlite::Result<Vec<JobData>> {
    let mut jobs = Vec::new();
    {
        let mut stmt = c.prepare(
            "SELECT j.id, j.kind, j.source_node_id, s.name, s.os, j.dest_node_id, t.name, t.os, \
             j.dest_dir, j.state, j.phase, j.waiting_for, j.error_json, j.created_at, j.updated_at, \
             j.finished_at FROM transfer_jobs j \
             JOIN nodes s ON s.id = j.source_node_id JOIN nodes t ON t.id = j.dest_node_id \
             ORDER BY j.created_at, j.id",
        )?;
        let rows = stmt.query_map([], |r| {
            let kind: String = r.get(1)?;
            let state: String = r.get(9)?;
            let phase: Option<String> = r.get(10)?;
            Ok(JobData {
                id: r.get(0)?,
                kind: enum_from(&kind).unwrap_or(TransferKind::Copy),
                source_node_id: r.get(2)?,
                source_node: r.get(3)?,
                source_os: r.get(4)?,
                dest_node_id: r.get(5)?,
                dest_node: r.get(6)?,
                dest_os: r.get(7)?,
                dest_dir: r.get(8)?,
                state: enum_from(&state).unwrap_or(State::Failed),
                phase: phase.and_then(|p| enum_from(&p)),
                current_item: None,
                waiting_for: r.get(11)?,
                error: from_json(r.get(12)?),
                items: Vec::new(),
                created_at_ms: r.get(13)?,
                updated_at_ms: r.get(14)?,
                finished_at_ms: r.get(15)?,
                finalized: false,
                dirty: false,
            })
        })?;
        for row in rows {
            jobs.push(row?);
        }
    }
    let mut stmt = c.prepare(&format!(
        "SELECT {ITEM_COLS} FROM transfer_items ORDER BY job_id, idx"
    ))?;
    let items = stmt
        .query_map([], item_from_row)?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);
    let mut by_job: std::collections::HashMap<String, Vec<ItemData>> =
        std::collections::HashMap::new();
    for (job_id, item) in items {
        by_job.entry(job_id).or_default().push(item);
    }
    for j in jobs.iter_mut() {
        j.items = by_job.remove(&j.id).unwrap_or_default();
        if j.state == State::Running {
            j.state = State::Queued;
            j.phase = None;
            j.dirty = true;
        }
        if j.state != State::WaitingNode {
            j.waiting_for = None;
        }
    }
    Ok(jobs)
}

pub fn delete_job(c: &Connection, id: &str) -> rusqlite::Result<()> {
    c.execute("DELETE FROM transfer_jobs WHERE id = ?1", [id])?;
    Ok(())
}

/// True when the node exists and hasn't been revoked.
pub fn node_usable(c: &Connection, id: &str) -> rusqlite::Result<bool> {
    Ok(c.query_row(
        "SELECT revoked_at IS NULL FROM nodes WHERE id = ?1",
        [id],
        |r| r.get::<_, bool>(0),
    )
    .optional()?
    .unwrap_or(false))
}

// --- manifest ------------------------------------------------------------

/// One line to add to an item's manifest.
#[derive(Debug, Clone)]
pub struct NewEntry {
    pub rel: String,
    pub kind: EntryKind,
    pub size: u64,
    pub mtime_ms: Option<i64>,
    pub mode: Option<u32>,
    /// Failed at the scan (can't be listed, name not usable on the
    /// destination).
    pub failed: Option<ErrorBody>,
}

pub fn clear_manifest(c: &Connection, job: &str, item: usize) -> rusqlite::Result<()> {
    c.execute(
        "DELETE FROM transfer_files WHERE job_id = ?1 AND item_idx = ?2",
        params![job, item as i64],
    )?;
    Ok(())
}

pub fn insert_entries(
    c: &mut Connection,
    job: &str,
    item: usize,
    first_seq: i64,
    entries: &[NewEntry],
) -> rusqlite::Result<()> {
    let tx = c.transaction()?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO transfer_files(job_id, item_idx, seq, rel, kind, size, mtime_ms, mode, state, error_json) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        )?;
        for (n, e) in entries.iter().enumerate() {
            stmt.execute(params![
                job,
                item as i64,
                first_seq + n as i64,
                e.rel,
                enum_str(&e.kind),
                e.size as i64,
                e.mtime_ms,
                e.mode,
                if e.failed.is_some() {
                    "failed"
                } else {
                    "pending"
                },
                json(&e.failed),
            ])?;
        }
    }
    tx.commit()
}

fn file_from_row(r: &Row<'_>) -> rusqlite::Result<FileRow> {
    let kind: String = r.get(2)?;
    let state: String = r.get(6)?;
    Ok(FileRow {
        seq: r.get(0)?,
        rel: r.get(1)?,
        kind: enum_from(&kind).unwrap_or(EntryKind::File),
        size: r.get::<_, i64>(3)?.max(0) as u64,
        mtime_ms: r.get(4)?,
        mode: r.get(5)?,
        state: FileState::parse(&state),
        attempts: r.get::<_, i64>(7)?.max(0) as u32,
        error: from_json(r.get(8)?),
    })
}

const FILE_COLS: &str = "seq, rel, kind, size, mtime_ms, mode, state, attempts, error_json";

/// Files still to copy, in order, after `after_seq`.
pub fn pending_files(
    c: &Connection,
    job: &str,
    item: usize,
    after_seq: i64,
    limit: usize,
) -> rusqlite::Result<Vec<FileRow>> {
    let mut stmt = c.prepare(&format!(
        "SELECT {FILE_COLS} FROM transfer_files WHERE job_id=?1 AND item_idx=?2 AND seq>?3 \
         AND kind='file' AND state='pending' ORDER BY seq LIMIT ?4"
    ))?;
    stmt.query_map(
        params![job, item as i64, after_seq, limit as i64],
        file_from_row,
    )?
    .collect()
}

/// The file of the item that was verified last (the highest `seq`).
pub fn last_done_file(c: &Connection, job: &str, item: usize) -> rusqlite::Result<Option<FileRow>> {
    c.query_row(
        &format!(
            "SELECT {FILE_COLS} FROM transfer_files WHERE job_id=?1 AND item_idx=?2 \
             AND kind='file' AND state='done' ORDER BY seq DESC LIMIT 1"
        ),
        params![job, item as i64],
        file_from_row,
    )
    .optional()
}

/// Folders below the item (not the item itself, not failed ones), `limit`
/// at a time. Ascending after `cursor`, or descending before it.
pub fn dirs_page(
    c: &Connection,
    job: &str,
    item: usize,
    cursor: Option<i64>,
    descending: bool,
    limit: usize,
) -> rusqlite::Result<Vec<FileRow>> {
    let (cmp, order) = if descending {
        ("seq < ?3", "DESC")
    } else {
        ("seq > ?3", "ASC")
    };
    let start = cursor.unwrap_or(if descending { i64::MAX } else { -1 });
    let mut stmt = c.prepare(&format!(
        "SELECT {FILE_COLS} FROM transfer_files WHERE job_id=?1 AND item_idx=?2 AND {cmp} \
         AND kind='dir' AND rel<>'' AND state<>'failed' ORDER BY seq {order} LIMIT ?4"
    ))?;
    stmt.query_map(
        params![job, item as i64, start, limit as i64],
        file_from_row,
    )?
    .collect()
}

#[allow(clippy::too_many_arguments)]
pub fn set_file_state(
    c: &Connection,
    job: &str,
    item: usize,
    seq: i64,
    state: FileState,
    digest: Option<&str>,
    error: Option<&ErrorBody>,
    confirmed: u64,
) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE transfer_files SET state=?4, digest=?5, error_json=?6, confirmed_offset=?7 \
         WHERE job_id=?1 AND item_idx=?2 AND seq=?3",
        params![
            job,
            item as i64,
            seq,
            state.as_str(),
            digest,
            error.and_then(|e| serde_json::to_string(e).ok()),
            confirmed as i64
        ],
    )?;
    Ok(())
}

pub fn note_attempt(
    c: &Connection,
    job: &str,
    item: usize,
    seq: i64,
    confirmed: u64,
) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE transfer_files SET attempts = attempts + 1, confirmed_offset=?4 \
         WHERE job_id=?1 AND item_idx=?2 AND seq=?3",
        params![job, item as i64, seq, confirmed as i64],
    )?;
    Ok(())
}

pub fn set_file_source(
    c: &Connection,
    job: &str,
    item: usize,
    seq: i64,
    size: u64,
    mtime_ms: Option<i64>,
    mode: Option<u32>,
) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE transfer_files SET size=?4, mtime_ms=?5, mode=?6, confirmed_offset=0 \
         WHERE job_id=?1 AND item_idx=?2 AND seq=?3",
        params![job, item as i64, seq, size as i64, mtime_ms, mode],
    )?;
    Ok(())
}

/// Puts failed files (and, with `all`, finished ones too) back to pending.
pub fn reset_files(c: &Connection, job: &str, item: usize, all: bool) -> rusqlite::Result<()> {
    c.execute(
        &format!(
            "UPDATE transfer_files SET state='pending', error_json=NULL, attempts=0, \
             confirmed_offset=CASE WHEN ?3 THEN 0 ELSE confirmed_offset END, \
             digest=CASE WHEN ?3 THEN NULL ELSE digest END \
             WHERE job_id=?1 AND item_idx=?2 AND (kind='file' AND ({}))",
            if all { "1" } else { "state='failed'" }
        ),
        params![job, item as i64, all],
    )?;
    Ok(())
}

/// (bytes of finished files, finished files, failed files) of an item.
pub fn tally(c: &Connection, job: &str, item: usize) -> rusqlite::Result<(u64, u64, u64)> {
    c.query_row(
        "SELECT COALESCE(SUM(CASE WHEN kind='file' AND state='done' THEN size END),0), \
                COALESCE(SUM(CASE WHEN kind='file' AND state='done' THEN 1 END),0), \
                COALESCE(SUM(CASE WHEN state='failed' THEN 1 END),0) \
         FROM transfer_files WHERE job_id=?1 AND item_idx=?2",
        params![job, item as i64],
        |r| {
            Ok((
                r.get::<_, i64>(0)?.max(0) as u64,
                r.get::<_, i64>(1)?.max(0) as u64,
                r.get::<_, i64>(2)?.max(0) as u64,
            ))
        },
    )
}

/// The failed lines of an item (at most `limit`), for its failure list.
pub fn failed_files(
    c: &Connection,
    job: &str,
    item: usize,
    limit: usize,
) -> rusqlite::Result<Vec<FileRow>> {
    let mut stmt = c.prepare(&format!(
        "SELECT {FILE_COLS} FROM transfer_files WHERE job_id=?1 AND item_idx=?2 AND state='failed' \
         ORDER BY seq LIMIT ?3"
    ))?;
    stmt.query_map(params![job, item as i64, limit as i64], file_from_row)?
        .collect()
}

/// How many lines the manifest has.
pub fn manifest_len(c: &Connection, job: &str, item: usize) -> rusqlite::Result<u64> {
    c.query_row(
        "SELECT COUNT(*) FROM transfer_files WHERE job_id=?1 AND item_idx=?2",
        params![job, item as i64],
        |r| r.get::<_, i64>(0).map(|n| n.max(0) as u64),
    )
}

/// What a fresh walk of the source found, for one entry.
#[derive(Debug, Clone)]
pub struct Seen {
    pub rel: String,
    pub kind: EntryKind,
    pub size: u64,
    pub mtime_ms: Option<i64>,
}

/// True when every one of `seen` is in the manifest as it was scanned (same
/// kind; for files the same size and time).
pub fn all_in_manifest(
    c: &Connection,
    job: &str,
    item: usize,
    seen: &[Seen],
) -> rusqlite::Result<bool> {
    let mut stmt = c.prepare(
        "SELECT kind, size, mtime_ms FROM transfer_files WHERE job_id=?1 AND item_idx=?2 AND rel=?3",
    )?;
    for s in seen {
        let row: Option<(String, i64, Option<i64>)> = stmt
            .query_row(params![job, item as i64, s.rel], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        let Some((kind, size, mtime)) = row else {
            return Ok(false);
        };
        if kind != enum_str(&s.kind) {
            return Ok(false);
        }
        if s.kind == EntryKind::File && (size.max(0) as u64 != s.size || mtime != s.mtime_ms) {
            return Ok(false);
        }
    }
    Ok(true)
}

// --- cleanup ---------------------------------------------------------------

pub fn add_cleanup(
    c: &Connection,
    receive_id: &str,
    node_id: &str,
    path: &str,
    now: i64,
) -> rusqlite::Result<()> {
    c.execute(
        "INSERT OR IGNORE INTO transfer_cleanup(receive_id, node_id, path, created_at) VALUES (?1,?2,?3,?4)",
        params![receive_id, node_id, path, now],
    )?;
    Ok(())
}

/// Stages waiting to be removed: (receive id, node id, path).
pub fn cleanup_rows(c: &Connection) -> rusqlite::Result<Vec<(String, String, String)>> {
    let mut stmt =
        c.prepare("SELECT receive_id, node_id, path FROM transfer_cleanup ORDER BY created_at")?;
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect()
}

pub fn remove_cleanup(c: &Connection, receive_id: &str) -> rusqlite::Result<()> {
    c.execute(
        "DELETE FROM transfer_cleanup WHERE receive_id = ?1",
        [receive_id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use keepnet_proto::ErrorCode;
    use keepnet_proto::api::{ConflictMode, TransferPhase};

    async fn db_with_nodes() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("k.db")).unwrap();
        db.call(|c| {
            for (id, name, os) in [("n1", "node-a", "linux"), ("n2", "node-b", "windows")] {
                c.execute(
                    "INSERT INTO nodes(id, name, os, arch, hostname, agent_version, enrolled_at, credential_hash) \
                     VALUES (?1, ?2, ?3, 'x', 'h', '1', 1, 'c')",
                    params![id, name, os],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
        (dir, db)
    }

    fn job(id: &str) -> JobData {
        let mut a = ItemData::new(
            0,
            "/srv/data/a.bin".into(),
            ConflictMode::Ask,
            "r0".repeat(8),
        );
        a.size = 10;
        let b = ItemData::new(
            1,
            "/srv/data/photos".into(),
            ConflictMode::KeepBoth,
            "r1".repeat(8),
        );
        JobData {
            id: id.into(),
            kind: TransferKind::Move,
            source_node_id: "n1".into(),
            source_node: "node-a".into(),
            source_os: "linux".into(),
            dest_node_id: "n2".into(),
            dest_node: "node-b".into(),
            dest_os: "windows".into(),
            dest_dir: "/C:/data".into(),
            state: State::Queued,
            phase: None,
            current_item: None,
            waiting_for: None,
            error: None,
            items: vec![a, b],
            created_at_ms: 100,
            updated_at_ms: 100,
            finished_at_ms: None,
            finalized: false,
            dirty: false,
        }
    }

    fn audit_count(c: &Connection) -> rusqlite::Result<i64> {
        c.query_row("SELECT COUNT(*) FROM audit_log", [], |r| r.get(0))
    }

    /// An item's audit row is written by the same transaction that saves it
    /// as ended: once, and not at all when that save doesn't go through.
    #[tokio::test]
    async fn an_ended_item_and_its_audit_row_are_saved_together() {
        let (_d, db) = db_with_nodes().await;
        let mut j = job("j-audit");
        let j2 = j.clone();
        db.call(move |c| insert_job(c, &j2)).await.unwrap();

        j.items[0].status = TransferItemStatus::Done;
        j.items[0].dest = Some("/C:/data/a.bin".into());
        j.items[0].dirty = true;
        j.items[0].audit_due = true;
        let snap = take_snapshot(&mut j);
        assert_eq!(snap.audits.len(), 1);
        assert_eq!(snap.audits[0].0, 0);
        assert_eq!(snap.audits[0].1.action, "transfer.move");
        assert_eq!(snap.audits[0].1.result, "ok");
        assert!(!j.items[0].audit_due, "the snapshot took the debt");
        db.call(move |c| save(c, &snap)).await.unwrap();
        assert_eq!(db.call(|c| audit_count(c)).await.unwrap(), 1);

        // Saving the item again (a replay, a later progress write) adds
        // nothing: the debt was paid with the first write.
        j.items[0].dirty = true;
        let snap = take_snapshot(&mut j);
        assert!(snap.audits.is_empty());
        db.call(move |c| save(c, &snap)).await.unwrap();
        assert_eq!(db.call(|c| audit_count(c)).await.unwrap(), 1);

        // A save that fails writes no row (and the caller still owes it).
        let mut ghost = job("j-ghost");
        ghost.items[0].status = TransferItemStatus::Done;
        ghost.items[0].dirty = true;
        ghost.items[0].audit_due = true;
        let snap = take_snapshot(&mut ghost);
        assert_eq!(snap.audits.len(), 1);
        assert!(db.call(move |c| save(c, &snap)).await.is_err());
        assert_eq!(db.call(|c| audit_count(c)).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn jobs_round_trip_and_running_goes_back_to_queued() {
        let (_d, db) = db_with_nodes().await;
        let mut j = job("j1");
        let j2 = j.clone();
        db.call(move |c| insert_job(c, &j2)).await.unwrap();

        j.state = State::Running;
        j.phase = Some(TransferPhase::Copying);
        j.items[0].status = TransferItemStatus::Failed;
        j.items[0].error = Some(ErrorBody::new(ErrorCode::NoSpace, "full"));
        j.items[0].bytes_total = 10;
        j.items[0].bytes_done = 4;
        j.items[0].partial = 3;
        j.items[0].dirty = true;
        j.items[1].kind = EntryKind::Dir;
        j.items[1].left_out = 2;
        j.items[1].source_kept = Some(ErrorBody::new(ErrorCode::Stale, "changed"));
        j.items[1].record_failure("x/y", ErrorBody::new(ErrorCode::NotFound, "gone"));
        j.items[1].dirty = true;
        let snap = take_snapshot(&mut j);
        assert_eq!(snap.items.len(), 2);
        assert!(j.items.iter().all(|i| !i.dirty));
        db.call(move |c| save(c, &snap)).await.unwrap();
        // Nothing changed since: nothing to write for the items.
        assert!(take_snapshot(&mut j).items.is_empty());

        let loaded = db.call(load_jobs).await.unwrap();
        assert_eq!(loaded.len(), 1);
        let l = &loaded[0];
        assert_eq!(l.state, State::Queued, "a running job resumes as queued");
        assert_eq!(l.phase, None);
        assert_eq!(
            (l.source_node.as_str(), l.dest_node.as_str()),
            ("node-a", "node-b")
        );
        assert_eq!(l.dest_os, "windows");
        assert_eq!(l.kind, TransferKind::Move);
        assert_eq!(l.items.len(), 2);
        assert_eq!(l.items[0].status, TransferItemStatus::Failed);
        assert_eq!(l.items[0].error.as_ref().unwrap().code, ErrorCode::NoSpace);
        assert_eq!(l.items[0].bytes_done, 4);
        assert_eq!(l.items[0].partial, 3);
        assert_eq!(l.items[1].kind, EntryKind::Dir);
        assert_eq!(l.items[1].conflict, ConflictMode::KeepBoth);
        assert_eq!(l.items[1].left_out, 2);
        assert_eq!(l.items[1].failures.len(), 1);
        assert_eq!(
            l.items[1].source_kept.as_ref().unwrap().code,
            ErrorCode::Stale
        );

        // Other states stay as they were.
        for (state, expect) in [
            (State::Paused, State::Paused),
            (State::NeedsAnswer, State::NeedsAnswer),
            (State::WaitingNode, State::WaitingNode),
            (State::Done, State::Done),
        ] {
            j.state = state;
            j.waiting_for = Some("node-b".into());
            j.items[0].dirty = true;
            let snap = take_snapshot(&mut j);
            db.call(move |c| save(c, &snap)).await.unwrap();
            let l = db.call(load_jobs).await.unwrap().remove(0);
            assert_eq!(l.state, expect);
            assert_eq!(
                l.waiting_for.is_some(),
                expect == State::WaitingNode,
                "{expect:?}"
            );
        }

        // Saving an item again must not touch its manifest.
        db.call(|c| {
            insert_entries(
                c,
                "j1",
                0,
                0,
                &[NewEntry {
                    rel: String::new(),
                    kind: EntryKind::File,
                    size: 1,
                    mtime_ms: None,
                    mode: None,
                    failed: None,
                }],
            )
        })
        .await
        .unwrap();
        j.items[0].dirty = true;
        j.items[0].status = TransferItemStatus::Running;
        let snap = take_snapshot(&mut j);
        db.call(move |c| save(c, &snap)).await.unwrap();
        assert_eq!(
            db.call(|c| manifest_len(c, "j1", 0)).await.unwrap(),
            1,
            "saving an item keeps its manifest"
        );

        // Deleting a job takes its items and manifest along.
        db.call(|c| {
            clear_manifest(c, "j1", 0)?;
            insert_entries(
                c,
                "j1",
                0,
                0,
                &[NewEntry {
                    rel: String::new(),
                    kind: EntryKind::File,
                    size: 1,
                    mtime_ms: None,
                    mode: None,
                    failed: None,
                }],
            )?;
            delete_job(c, "j1")?;
            assert_eq!(manifest_len(c, "j1", 0)?, 0);
            Ok(())
        })
        .await
        .unwrap();
        assert!(db.call(load_jobs).await.unwrap().is_empty());
    }

    fn entry(rel: &str, kind: EntryKind, size: u64) -> NewEntry {
        NewEntry {
            rel: rel.into(),
            kind,
            size,
            mtime_ms: Some(size as i64),
            mode: Some(0o644),
            failed: None,
        }
    }

    #[tokio::test]
    async fn manifest_queries() {
        let (_d, db) = db_with_nodes().await;
        let j = job("j1");
        db.call(move |c| {
            insert_job(c, &j)?;
            let mut e = vec![
                entry("", EntryKind::Dir, 0),
                entry("a", EntryKind::Dir, 0),
                entry("a/one.txt", EntryKind::File, 5),
                entry("a/b", EntryKind::Dir, 0),
                entry("a/b/two.txt", EntryKind::File, 7),
                entry("c.txt", EntryKind::File, 11),
            ];
            e.push(NewEntry {
                failed: Some(ErrorBody::new(ErrorCode::PermissionDenied, "no")),
                ..entry("locked", EntryKind::Dir, 0)
            });
            insert_entries(c, "j1", 1, 0, &e)?;

            // Pending files in pre-order, resumable by cursor.
            let files = pending_files(c, "j1", 1, -1, 2)?;
            assert_eq!(
                files.iter().map(|f| f.rel.as_str()).collect::<Vec<_>>(),
                ["a/one.txt", "a/b/two.txt"]
            );
            let next = pending_files(c, "j1", 1, files[1].seq, 10)?;
            assert_eq!(next.len(), 1);
            assert_eq!(next[0].rel, "c.txt");
            assert_eq!(next[0].mode, Some(0o644));

            // Folders: the item itself and failed ones are left out.
            let up = dirs_page(c, "j1", 1, None, false, 10)?;
            assert_eq!(
                up.iter().map(|f| f.rel.as_str()).collect::<Vec<_>>(),
                ["a", "a/b"]
            );
            let down = dirs_page(c, "j1", 1, None, true, 10)?;
            assert_eq!(
                down.iter().map(|f| f.rel.as_str()).collect::<Vec<_>>(),
                ["a/b", "a"],
                "deepest first"
            );
            let page = dirs_page(c, "j1", 1, Some(up[0].seq), false, 10)?;
            assert_eq!(page.len(), 1);

            // State changes and the tally.
            set_file_state(
                c,
                "j1",
                1,
                files[0].seq,
                FileState::Done,
                Some("ab"),
                None,
                5,
            )?;
            set_file_state(
                c,
                "j1",
                1,
                files[1].seq,
                FileState::Failed,
                None,
                Some(&ErrorBody::new(ErrorCode::HashMismatch, "bad")),
                0,
            )?;
            assert_eq!(
                tally(c, "j1", 1)?,
                (5, 1, 2),
                "locked folder counts as failed"
            );
            let failed = failed_files(c, "j1", 1, 10)?;
            assert_eq!(
                failed.iter().map(|f| f.rel.as_str()).collect::<Vec<_>>(),
                ["a/b/two.txt", "locked"]
            );
            assert_eq!(
                failed[0].error.as_ref().unwrap().code,
                ErrorCode::HashMismatch
            );

            // Retry: only failed files go back; with `all`, finished ones too.
            reset_files(c, "j1", 1, false)?;
            assert_eq!(
                tally(c, "j1", 1)?,
                (5, 1, 1),
                "the locked folder is not a file"
            );
            assert_eq!(pending_files(c, "j1", 1, -1, 10)?.len(), 2);
            reset_files(c, "j1", 1, true)?;
            assert_eq!(tally(c, "j1", 1)?.0, 0);
            assert_eq!(pending_files(c, "j1", 1, -1, 10)?.len(), 3);

            note_attempt(c, "j1", 1, files[0].seq, 3)?;
            set_file_source(c, "j1", 1, files[0].seq, 9, Some(1), None)?;
            let f = pending_files(c, "j1", 1, -1, 1)?.remove(0);
            assert_eq!((f.size, f.attempts, f.mode), (9, 1, None));
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_fresh_walk_is_compared_with_the_manifest() {
        let (_d, db) = db_with_nodes().await;
        let j = job("j1");
        db.call(move |c| {
            insert_job(c, &j)?;
            insert_entries(
                c,
                "j1",
                1,
                0,
                &[
                    entry("", EntryKind::Dir, 0),
                    entry("f", EntryKind::File, 5),
                    entry("d", EntryKind::Dir, 0),
                ],
            )?;
            assert_eq!(manifest_len(c, "j1", 1)?, 3);
            let seen = |rel: &str, kind, size: u64, mtime| Seen {
                rel: rel.into(),
                kind,
                size,
                mtime_ms: mtime,
            };
            assert!(all_in_manifest(
                c,
                "j1",
                1,
                &[
                    seen("f", EntryKind::File, 5, Some(5)),
                    seen("d", EntryKind::Dir, 0, Some(99))
                ]
            )?);
            // A folder's own time may differ; a file's size or time may not.
            assert!(!all_in_manifest(
                c,
                "j1",
                1,
                &[seen("f", EntryKind::File, 6, Some(5))]
            )?);
            assert!(!all_in_manifest(
                c,
                "j1",
                1,
                &[seen("f", EntryKind::File, 5, Some(6))]
            )?);
            assert!(!all_in_manifest(
                c,
                "j1",
                1,
                &[seen("f", EntryKind::Dir, 0, None)]
            )?);
            assert!(!all_in_manifest(
                c,
                "j1",
                1,
                &[seen("new", EntryKind::File, 1, None)]
            )?);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn cleanup_rows_survive_the_job() {
        let (_d, db) = db_with_nodes().await;
        db.call(|c| {
            add_cleanup(c, "r1", "n2", "/C:/data/a", 5)?;
            add_cleanup(c, "r1", "n2", "/C:/data/a", 6)?;
            add_cleanup(c, "r2", "n2", "/C:/data/b", 7)?;
            assert_eq!(cleanup_rows(c)?.len(), 2, "one row per stage");
            remove_cleanup(c, "r1")?;
            assert_eq!(
                cleanup_rows(c)?,
                [("r2".to_string(), "n2".to_string(), "/C:/data/b".to_string())]
            );
            assert!(node_usable(c, "n1")?);
            assert!(!node_usable(c, "nope")?);
            c.execute("UPDATE nodes SET revoked_at = 1 WHERE id = 'n1'", [])?;
            assert!(!node_usable(c, "n1")?);
            // Removing the node removes its pending cleanups.
            c.execute("DELETE FROM nodes WHERE id = 'n2'", [])?;
            assert!(cleanup_rows(c)?.is_empty());
            Ok(())
        })
        .await
        .unwrap();
    }
}
