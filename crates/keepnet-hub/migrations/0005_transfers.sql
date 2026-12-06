-- Copies and moves between nodes (M5). Times are Unix milliseconds. A job
-- keeps running without a browser; this is what lets it survive a hub
-- restart. The files themselves are never stored here, only the manifest
-- (what was found on the source and how far each file got).

CREATE TABLE transfer_jobs (
    id             TEXT PRIMARY KEY,
    kind           TEXT NOT NULL,                -- copy | move
    source_node_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    dest_node_id   TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    dest_dir       TEXT NOT NULL,
    state          TEXT NOT NULL,                -- TransferState, snake_case
    phase          TEXT,
    current        TEXT,
    waiting_for    TEXT,
    error_json     TEXT,
    bytes_total    INTEGER NOT NULL DEFAULT 0,
    bytes_done     INTEGER NOT NULL DEFAULT 0,
    files_total    INTEGER NOT NULL DEFAULT 0,
    files_done     INTEGER NOT NULL DEFAULT 0,
    created_at     INTEGER NOT NULL,
    updated_at     INTEGER NOT NULL,
    finished_at    INTEGER
);
CREATE INDEX transfer_jobs_created_idx ON transfer_jobs(created_at);

-- One source path of a job. `receive_id` names the hidden stage on the
-- destination; `stage_open` is set before the stage is first requested, so a
-- cancel always knows whether there may be something to clean up.
-- `finishing` is set (and saved) before the destination is asked to move the
-- stage into place, and cleared when the answer is saved together with
-- `dest`: after a crash an item that is `finishing` asks again (the
-- destination answers with the copy it already made), and one with a `dest`
-- is never opened again.
CREATE TABLE transfer_items (
    job_id          TEXT NOT NULL REFERENCES transfer_jobs(id) ON DELETE CASCADE,
    idx             INTEGER NOT NULL,
    source          TEXT NOT NULL,
    name            TEXT NOT NULL,
    kind            TEXT NOT NULL,               -- file | dir
    status          TEXT NOT NULL,               -- TransferItemStatus
    conflict        TEXT NOT NULL,               -- ConflictMode
    receive_id      TEXT NOT NULL,
    stage_open      INTEGER NOT NULL DEFAULT 0,
    finishing       INTEGER NOT NULL DEFAULT 0,
    dirs_made       INTEGER NOT NULL DEFAULT 0,  -- the stage's folders exist
    scanned         INTEGER NOT NULL DEFAULT 0,
    size            INTEGER NOT NULL DEFAULT 0,  -- the item's own size (files)
    mtime_ms        INTEGER,
    mode            INTEGER,
    dest            TEXT,
    existing_json   TEXT,
    bytes_total     INTEGER NOT NULL DEFAULT 0,
    bytes_done      INTEGER NOT NULL DEFAULT 0,   -- bytes of finished files
    partial_bytes   INTEGER NOT NULL DEFAULT 0,   -- how far the file in flight got
    files_total     INTEGER NOT NULL DEFAULT 0,
    files_done      INTEGER NOT NULL DEFAULT 0,
    files_failed    INTEGER NOT NULL DEFAULT 0,
    left_out        INTEGER NOT NULL DEFAULT 0,
    source_kept_json TEXT,
    error_json      TEXT,
    failures_json   TEXT,
    PRIMARY KEY (job_id, idx)
);

-- The per-file manifest of an item, pre-order (`seq`): the item itself is
-- `rel = ''`. `confirmed_offset` is the last length the destination reported
-- for the file (the destination is asked again before every attempt).
CREATE TABLE transfer_files (
    job_id           TEXT NOT NULL,
    item_idx         INTEGER NOT NULL,
    seq              INTEGER NOT NULL,
    rel              TEXT NOT NULL,
    kind             TEXT NOT NULL,              -- file | dir
    size             INTEGER NOT NULL DEFAULT 0,
    mtime_ms         INTEGER,
    mode             INTEGER,
    state            TEXT NOT NULL DEFAULT 'pending', -- pending | done | failed
    confirmed_offset INTEGER NOT NULL DEFAULT 0,
    digest           TEXT,
    error_json       TEXT,
    attempts         INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (job_id, item_idx, seq),
    FOREIGN KEY (job_id, item_idx) REFERENCES transfer_items(job_id, idx) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE UNIQUE INDEX transfer_files_rel_idx ON transfer_files(job_id, item_idx, rel);

-- Stages on a destination node that still have to be removed (a cancelled or
-- dismissed job whose node was offline). Independent of the job rows, so a
-- dismissed job can't lose its cleanup.
CREATE TABLE transfer_cleanup (
    receive_id TEXT PRIMARY KEY,
    node_id    TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    path       TEXT NOT NULL,                    -- the item's final target path
    created_at INTEGER NOT NULL
);
