-- Keepnet hub schema, version 2: index settings and per-node index state.
-- The index itself lives in index.db (see src/index/schema.sql).

-- Hub-wide index settings, one JSON value per key. Keys: 'ignore' (a JSON
-- array of patterns; absent means the built-in defaults).
CREATE TABLE index_settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

-- Per-node index state.
CREATE TABLE node_index (
    node_id        TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE,
    -- JSON array of opted-in network mount points (wire paths).
    network_mounts TEXT NOT NULL DEFAULT '[]',
    -- The agent's last AgentIndexStatus (JSON), kept while offline.
    status_json    TEXT,
    -- The agent advertised the `index` capability on its last connect.
    supported      INTEGER NOT NULL DEFAULT 0,
    status_at      INTEGER
);
