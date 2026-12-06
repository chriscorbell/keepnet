-- Preview cache index. The files themselves live in <data_dir>/previews.
CREATE TABLE preview_cache (
    key TEXT PRIMARY KEY,            -- CacheKey::digest()
    node_id TEXT NOT NULL,
    path TEXT NOT NULL,
    variant TEXT NOT NULL,           -- thumb | image | office-pdf
    mime TEXT,                       -- NULL for a failure entry
    bytes INTEGER NOT NULL DEFAULT 0,
    failure TEXT,                    -- why making it failed (negative entry)
    created_ms INTEGER NOT NULL,
    used_ms INTEGER NOT NULL
);
CREATE INDEX preview_cache_used ON preview_cache(used_ms);
-- Expired failures are found (and swept) through this small index.
CREATE INDEX preview_cache_failures ON preview_cache(created_ms) WHERE mime IS NULL;
