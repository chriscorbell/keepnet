-- The hub's file index, stored in its own database file (`index.db` in the
-- data directory) so that index writes never hold the lock the main database
-- (sessions, nodes, audit log) needs. It is derived data: when the schema
-- version changes, or the file is deleted, the hub starts an empty index and
-- every agent re-sends a full walk.
--
-- Paths are wire paths. An entry's path is `parent || '/' || name`, except
-- for top-level entries (parent '/'), whose path is '/' || name. The root
-- folder '/' itself is a row with parent '' and name '' that exists only to
-- hold its listing mtime; it is never returned by listings or search.

CREATE TABLE index_nodes (
    nkey        INTEGER PRIMARY KEY AUTOINCREMENT, -- never reused after a node is removed
    node_id     TEXT NOT NULL UNIQUE,        -- nodes.id in the main database
    epoch       TEXT,                        -- change cursor: agent epoch ...
    seq         INTEGER NOT NULL DEFAULT 0,  -- ... and last applied batch
    last_update INTEGER,                     -- Unix ms of the last applied batch
    -- 1 from the moment the hub asks for folder stamps until its last rescan
    -- request was answered: a start that comes back `journal` meanwhile
    -- reconciles again.
    reconcile_pending INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE entries (
    id           INTEGER PRIMARY KEY,
    nkey         INTEGER NOT NULL,
    parent       TEXT NOT NULL,
    name         TEXT NOT NULL,
    ext          TEXT NOT NULL DEFAULT '',  -- lower-case extension, no dot
    kind         INTEGER NOT NULL,          -- 0 file, 1 dir, 2 other
    category     INTEGER NOT NULL,          -- see index::store::category_code
    size         INTEGER NOT NULL DEFAULT 0,
    mtime        INTEGER,                   -- Unix ms
    flags        INTEGER NOT NULL DEFAULT 0, -- 1 symlink, 2 hidden
    -- Folders: the dir_mtime_ms of the last complete listing applied, and
    -- whether one was applied at all (mtime can be unknown).
    listed_mtime INTEGER,
    listed       INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX entries_loc ON entries(nkey, parent, name);

-- Trigram full-text index over names and parent paths: any substring of 3+
-- characters matches. External content: rows live in `entries` only.
CREATE VIRTUAL TABLE entries_fts USING fts5(
    name, parent,
    content = 'entries', content_rowid = 'id',
    tokenize = 'trigram remove_diacritics 1'
);
CREATE TRIGGER entries_ai AFTER INSERT ON entries BEGIN
    INSERT INTO entries_fts(rowid, name, parent) VALUES (new.id, new.name, new.parent);
END;
CREATE TRIGGER entries_ad AFTER DELETE ON entries BEGIN
    INSERT INTO entries_fts(entries_fts, rowid, name, parent) VALUES ('delete', old.id, old.name, old.parent);
END;
CREATE TRIGGER entries_au AFTER UPDATE OF name, parent ON entries BEGIN
    INSERT INTO entries_fts(entries_fts, rowid, name, parent) VALUES ('delete', old.id, old.name, old.parent);
    INSERT INTO entries_fts(rowid, name, parent) VALUES (new.id, new.name, new.parent);
END;
