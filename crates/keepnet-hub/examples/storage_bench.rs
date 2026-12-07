//! Storage benchmark: times `GET /api/v1/storage/largest`'s query (the
//! hub's `index::largest::largest`) on a big synthetic index, and what the
//! index it needs costs ingest.
//!
//! ```text
//! cargo run --release -p keepnet-hub --example storage_bench -- <entries> [db-path] [--rounds N] [--hidden-boost N] [--ingest-rows N]
//! ```
//!
//! Prefer `scripts/bench-storage.sh`. A new `db-path` (default
//! `target/bench/storage-<entries>.db`) is generated here: four nodes, 95%
//! files, heavy-tailed sizes, and a fifth of the folders under a dot folder
//! (`/srv/.cache/...`) whose files are `--hidden-boost` times bigger
//! (default 20, so the biggest files are mostly hidden: the worst case for
//! `exclude_hidden`, which has to walk past them). The generator skips the
//! trigram index (this query never reads it). Any index database made by
//! `search_bench` works too (`db-path` of an existing file is reused as is,
//! nodes included). Opening the database goes through `IndexStore::open`
//! like the hub does, so the time to add `entries_largest` to an existing
//! index (the upgrade path) is measured and printed.
//!
//! `--ingest-rows` (default 300,000, 0 skips) inserts that many rows in
//! 2,000-row batches into two fresh indexes, one with `entries_largest` and
//! one without, with the search triggers in place, and prints both times.

use keepnet_hub::index::IndexStore;
use keepnet_hub::index::largest::{Cursor, DEFAULT_BUDGET, LargestRequest, explain, largest};
use keepnet_hub::index::search::SearchNode;
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::time::Instant;

const NODES: i64 = 4;

fn remove_db_files(path: &Path) {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut p = path.as_os_str().to_owned();
        p.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(p));
    }
}

/// Writes the synthetic index. Everything is one SQL statement per node, so
/// SQLite generates the rows itself.
fn generate(path: &Path, total: i64, hidden_boost: i64) -> anyhow::Result<()> {
    // The real schema, created by the hub's own code.
    drop(IndexStore::open(path)?);
    let c = Connection::open(path)?;
    c.pragma_update(None, "journal_mode", "WAL")?;
    c.pragma_update(None, "synchronous", "OFF")?;
    c.pragma_update(None, "cache_size", -262_144)?;
    // Not needed here, and slow to maintain for millions of rows.
    for t in ["entries_ai", "entries_ad", "entries_au"] {
        c.execute(&format!("DROP TRIGGER {t}"), [])?;
    }
    c.execute("DROP INDEX entries_largest", [])?;
    let per_node = total / NODES;
    let tx = c.unchecked_transaction()?;
    for k in 1..=NODES {
        tx.execute(
            "INSERT INTO index_nodes(nkey, node_id, epoch, seq, last_update) VALUES (?1, ?2, 'bench', 1, 0)",
            params![k, format!("bench-node-{k}")],
        )?;
        // Row i: folder d = i / 500 (about 500 files each). A fifth of the
        // folders are below /srv/.cache; one file in 20 is a dotfile; one in
        // 20 is a folder. Sizes are heavy-tailed (x*x/1000, up to ~1e9),
        // times the boost under the dot folder.
        tx.execute(
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < ?2 - 1) \
             INSERT INTO entries(nkey, parent, name, ext, kind, category, size, mtime, flags) \
             SELECT ?1, \
                    CASE WHEN (i / 500) % 5 = 0 \
                         THEN '/srv/.cache/app' || ((i / 500) % 13) || '/set' || (i / 500) \
                         ELSE '/srv/vol' || ((i / 500) % 7) || '/group' || ((i / 500) % 40) || '/set' || (i / 500) END, \
                    CASE WHEN i % 20 = 7 THEN '.hidden' || i ELSE 'file' || i || '.bin' END, \
                    'bin', \
                    CASE WHEN i % 20 = 3 THEN 1 ELSE 0 END, \
                    7, \
                    CASE WHEN i % 20 = 3 THEN 0 ELSE \
                         ((abs(random()) % 1000000) * (abs(random()) % 1000) / 1000) * \
                         CASE WHEN (i / 500) % 5 = 0 THEN ?3 ELSE 1 END END, \
                    1700000000000 + (abs(random()) % 100000000000), \
                    CASE WHEN i % 20 = 7 THEN 2 ELSE 0 END \
             FROM n",
            params![k, per_node, hidden_boost],
        )?;
    }
    tx.commit()?;
    c.execute_batch("ANALYZE; PRAGMA wal_checkpoint(TRUNCATE);")?;
    Ok(())
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[i]
}

struct Case {
    label: String,
    nodes: Vec<usize>,
    limit: usize,
    after: Option<Cursor>,
    exclude_hidden: bool,
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let mut entries: Option<i64> = None;
    let mut db: Option<PathBuf> = None;
    let mut rounds = 8usize;
    let mut hidden_boost = 20i64;
    let mut ingest_rows = 300_000i64;
    let mut budget = DEFAULT_BUDGET;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--rounds" => rounds = args.next().and_then(|v| v.parse().ok()).unwrap_or(8),
            "--hidden-boost" => {
                hidden_boost = args.next().and_then(|v| v.parse().ok()).unwrap_or(20)
            }
            "--budget-ms" => {
                budget = std::time::Duration::from_millis(
                    args.next().and_then(|v| v.parse().ok()).unwrap_or(1500),
                )
            }
            "--ingest-rows" => {
                ingest_rows = args.next().and_then(|v| v.parse().ok()).unwrap_or(300_000)
            }
            _ if entries.is_none() => entries = Some(a.replace('_', "").parse()?),
            _ => db = Some(PathBuf::from(a)),
        }
    }
    let entries = entries.ok_or_else(|| {
        anyhow::anyhow!("usage: storage_bench <entries> [db-path] [--rounds N] [--hidden-boost N] [--ingest-rows N]")
    })?;
    let db = db.unwrap_or_else(|| PathBuf::from(format!("target/bench/storage-{entries}.db")));
    if let Some(dir) = db.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if db.exists() {
        eprintln!("reusing {}", db.display());
    } else {
        eprintln!("generating {entries} entries into {}", db.display());
        let mut tmp = db.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        remove_db_files(&tmp);
        let t = Instant::now();
        generate(&tmp, entries, hidden_boost)?;
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut p = tmp.clone().into_os_string();
            p.push(suffix);
            let _ = std::fs::remove_file(PathBuf::from(p));
        }
        std::fs::rename(&tmp, &db)?;
        eprintln!("generated in {:.0} s", t.elapsed().as_secs_f64());
    }

    // Opening adds `entries_largest` to a database made without it.
    let t = Instant::now();
    let index = IndexStore::open(&db)?;
    let open_ms = t.elapsed().as_secs_f64() * 1000.0;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let (rows, files, node_ids, db_bytes, idx_bytes): (i64, i64, Vec<String>, u64, u64) = index
            .read(|c| {
                let rows = c.query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))?;
                let files =
                    c.query_row("SELECT COUNT(*) FROM entries WHERE kind = 0", [], |r| r.get(0))?;
                let ids = c
                    .prepare("SELECT node_id FROM index_nodes ORDER BY nkey")?
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<Vec<String>, _>>()?;
                let bytes = |sql: &str| -> rusqlite::Result<u64> {
                    Ok(c.query_row(sql, [], |r| r.get::<_, Option<i64>>(0))?.unwrap_or(0) as u64)
                };
                Ok((
                    rows,
                    files,
                    ids,
                    bytes("SELECT SUM(pgsize) FROM dbstat")?,
                    bytes("SELECT SUM(pgsize) FROM dbstat WHERE name = 'entries_largest'")?,
                ))
            })
            .await?;
        println!("# Storage benchmark: {rows} entries ({files} files), {} nodes", node_ids.len());
        println!(
            "\nopen (adds `entries_largest` when missing): {open_ms:.0} ms; file {:.0} MB, \
             `entries_largest` {:.0} MB ({:.1} bytes per file)",
            db_bytes as f64 / 1e6,
            idx_bytes as f64 / 1e6,
            idx_bytes as f64 / files.max(1) as f64
        );
        let nodes: Vec<SearchNode> = node_ids
            .iter()
            .map(|id| SearchNode {
                id: id.clone(),
                name: id.trim_start_matches("bench-").to_string(),
                online: true,
                roots: vec!["/srv".into()],
            })
            .collect();
        let all: Vec<usize> = (0..nodes.len()).collect();

        // Cursors at depths into the size order (found once, not timed).
        let cursor_at = |offset: i64, nkey: Option<i64>| -> anyhow::Result<Cursor> {
            let r = index.path();
            let c = Connection::open_with_flags(r, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let sql = match nkey {
                Some(k) => format!(
                    "SELECT size, id FROM entries WHERE kind = 0 AND nkey = {k} ORDER BY size DESC, id DESC LIMIT 1 OFFSET {offset}"
                ),
                None => format!(
                    "SELECT size, id FROM entries WHERE kind = 0 ORDER BY size DESC, id DESC LIMIT 1 OFFSET {offset}"
                ),
            };
            Ok(c.query_row(&sql, [], |r| Ok(Cursor { size: r.get(0)?, id: r.get(1)? }))?)
        };
        let deep = cursor_at(files / 4, None)?;
        let deeper = cursor_at(files - 10_000, None)?;
        let deep_b = cursor_at(files / 8, Some(2))?;

        let mut cases: Vec<Case> = Vec::new();
        for exclude_hidden in [false, true] {
            let h = if exclude_hidden { " (exclude hidden)" } else { "" };
            let case = |label: &str, nodes: Vec<usize>, limit, after| Case {
                label: format!("{label}{h}"),
                nodes,
                limit,
                after,
                exclude_hidden,
            };
            cases.push(case("first page, all nodes, 50", all.clone(), 50, None));
            cases.push(case("first page, all nodes, 200", all.clone(), 200, None));
            cases.push(case("deep page (25% in), 50", all.clone(), 50, Some(deep)));
            cases.push(case("deepest page (10,000 from the end), 50", all.clone(), 50, Some(deeper)));
            cases.push(case("one node, first page, 50", vec![1], 50, None));
            cases.push(case("one node, deep page (12% in), 50", vec![1], 50, Some(deep_b)));
        }

        println!("\n| case | p50 ms | p95 ms | max ms | rows returned |\n|---|---:|---:|---:|---:|");
        for case in &cases {
            let mut times = Vec::new();
            let mut returned = 0;
            for round in 0..rounds.max(1) + 1 {
                let req = LargestRequest {
                    nodes: case.nodes.iter().map(|i| nodes[*i].clone()).collect(),
                    limit: case.limit,
                    after: case.after,
                    exclude_hidden: case.exclude_hidden,
                    budget,
                };
                let t = Instant::now();
                let r = largest(&index, req).await?;
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                returned = r.items.len();
                // The first round warms the cache and is left out.
                if round > 0 {
                    times.push(ms);
                }
            }
            times.sort_by(|a, b| a.partial_cmp(b).unwrap());
            println!(
                "| {} | {:.2} | {:.2} | {:.2} | {returned} |",
                case.label,
                pct(&times, 0.5),
                pct(&times, 0.95),
                times.last().unwrap()
            );
        }

        // How far a hidden-filtered walk has to read for the first page.
        let (visible, skipped): (i64, i64) = index
            .read(|c| {
                let mut stmt = c.prepare(
                    "SELECT (e.flags & 2) = 0 AND e.name NOT LIKE '.%' AND e.parent NOT LIKE '/srv/.%' \
                     FROM entries e WHERE e.kind = 0 ORDER BY e.size DESC, e.id DESC LIMIT 400000",
                )?;
                let mut rows = stmt.query([])?;
                let (mut v, mut hidden) = (0i64, 0i64);
                while let Some(r) = rows.next()? {
                    if r.get::<_, i64>(0)? == 1 {
                        v += 1;
                        if v == 50 {
                            break;
                        }
                    } else {
                        hidden += 1;
                    }
                }
                Ok((v, hidden))
            })
            .await?;
        println!(
            "\nWalking all nodes in size order, the first {visible} visible files come after {skipped} hidden ones."
        );

        println!("\nQuery plan (one node, with cursor):");
        let plan = index.read(|c| explain(c, 1, true)).await?;
        println!("- {}", plan.replace('\n', "; "));

        // Out of scope for the endpoint: summing sizes per folder.
        let t = Instant::now();
        let folders: i64 = index
            .read(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM (SELECT parent, SUM(size) s FROM entries WHERE kind = 0 \
                     GROUP BY nkey, parent ORDER BY s DESC LIMIT 50)",
                    [],
                    |r| r.get(0),
                )
            })
            .await?;
        println!(
            "\nFor comparison, the 50 largest folders by summed size (one GROUP BY over every file): {:.0} ms ({folders} rows).",
            t.elapsed().as_secs_f64() * 1000.0
        );
        Ok::<_, anyhow::Error>(())
    })?;

    if ingest_rows > 0 {
        println!(
            "\nIngest: {ingest_rows} rows in 2,000-row batches, search triggers on, fresh index each"
        );
        println!("\n| indexes | seconds | rows/s |\n|---|---:|---:|");
        for with_largest in [false, true] {
            let dir = tempfile::tempdir()?;
            let store = IndexStore::open(&dir.path().join("index.db"))?;
            rt.block_on(store.write(move |c| {
                if !with_largest {
                    c.execute("DROP INDEX entries_largest", [])?;
                }
                Ok(())
            }))?;
            let t = Instant::now();
            rt.block_on(async {
                let mut written = 0i64;
                while written < ingest_rows {
                    let from = written;
                    store
                        .write(move |c| {
                            let tx = c.transaction()?;
                            {
                                let mut stmt = tx.prepare_cached(
                                    "INSERT INTO entries(nkey, parent, name, ext, kind, category, size, mtime, flags) \
                                     VALUES (1, ?1, ?2, 'bin', 0, 7, ?3, ?4, 0)",
                                )?;
                                for i in from..(from + 2000).min(ingest_rows) {
                                    // Pseudo-random sizes: the index sees them out of order.
                                    let size = (i.wrapping_mul(2_654_435_761) % 1_000_003) * 997;
                                    stmt.execute(params![
                                        format!("/srv/vol{}/group{}/set{}", i % 7, i % 40, i / 500),
                                        format!("file{i}.bin"),
                                        size,
                                        1_700_000_000_000 + i
                                    ])?;
                                }
                            }
                            tx.commit()
                        })
                        .await?;
                    written += 2000;
                }
                Ok::<_, anyhow::Error>(())
            })?;
            let s = t.elapsed().as_secs_f64();
            println!(
                "| {} | {s:.2} | {:.0} |",
                if with_largest {
                    "with `entries_largest`"
                } else {
                    "without"
                },
                ingest_rows as f64 / s
            );
        }
    }
    Ok(())
}
