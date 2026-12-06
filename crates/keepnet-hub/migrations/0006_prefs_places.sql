-- Folder shortcuts the agent reports on connect, and the owner's view
-- preferences (the web UI's settings, kept here so they follow the owner
-- from device to device). Times are Unix milliseconds.

-- From the agent's last hello; NULL / '[]' for an agent that sends none.
ALTER TABLE nodes ADD COLUMN home_path TEXT;
ALTER TABLE nodes ADD COLUMN start_path TEXT;
ALTER TABLE nodes ADD COLUMN places_json TEXT NOT NULL DEFAULT '[]';

-- One row per signed-in user (there is one owner today), holding the whole
-- `Prefs` document as JSON. No row means every preference is at its default.
CREATE TABLE owner_prefs (
    user_id    INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    prefs_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
