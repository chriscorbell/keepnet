-- File management (M4): resumable upload sessions, pinned folders, recent
-- files. Times are Unix milliseconds. The trash itself lives on the nodes.

-- An upload the browser is sending in chunks. The bytes live in a hidden
-- partial file next to `path` on the node; this row lets a dropped
-- connection (or a hub restart) resume, and lets stale ones be cleaned up.
CREATE TABLE uploads (
    id          TEXT PRIMARY KEY,
    node_id     TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    path        TEXT NOT NULL,        -- the target wire path
    size        INTEGER NOT NULL,
    mtime_ms    INTEGER,
    conflict    TEXT NOT NULL,        -- ConflictMode, snake_case
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);
CREATE INDEX uploads_updated_idx ON uploads(updated_at);

CREATE TABLE pins (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    node_id    TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    path       TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE (node_id, path)
);

CREATE TABLE recent (
    node_id  TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    path     TEXT NOT NULL,
    name     TEXT NOT NULL,
    action   TEXT NOT NULL,           -- RecentAction, snake_case
    at       INTEGER NOT NULL,
    PRIMARY KEY (node_id, path)
);
CREATE INDEX recent_at_idx ON recent(at);

CREATE INDEX audit_action_idx ON audit_log(action);
